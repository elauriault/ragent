//! Tools from MCP servers. Only `connect` knows how a server is reached, so
//! supporting remote servers means adding a transport there.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ContentBlock,
    Implementation, ProtocolVersion, Tool,
};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService,
};
use rmcp::transport::{IntoTransport, TokioChildProcess};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::process::Command;
use tokio::time;

use crate::chat::{FunctionDefinition, ToolDefinition};

const CONFIG_FILE: &str = "mcp.json";
const LOG_FILE: &str = "mcp.log";
// Generous, because launchers such as npx may download the server first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_RESULT_CHARS: usize = 20_000;
const MAX_TOOL_NAME_CHARS: usize = 64;

#[derive(Debug)]
pub enum McpError {
    Unreadable(io::Error),
    InvalidConfig(serde_json::Error),
    RemoteServer {
        server: String,
        url: String,
    },
    Connection {
        server: String,
        cause: Box<dyn Error>,
    },
    DuplicateTool(String),
    Log(io::Error),
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(_) => write!(f, "cannot read {CONFIG_FILE}"),
            Self::InvalidConfig(_) => write!(f, "{CONFIG_FILE} is not valid"),
            Self::RemoteServer { server, url } => write!(
                f,
                "cannot use MCP server {server:?} at {url}: remote servers are not supported yet"
            ),
            Self::Connection { server, .. } => {
                write!(f, "cannot start MCP server {server:?} (see {LOG_FILE})")
            }
            Self::Log(_) => write!(f, "cannot write {LOG_FILE}"),
            Self::DuplicateTool(name) => write!(f, "two MCP tools are both named {name}"),
        }
    }
}

impl Error for McpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unreadable(error) | Self::Log(error) => Some(error),
            Self::InvalidConfig(error) => Some(error),
            Self::Connection { cause, .. } => Some(cause.as_ref()),
            Self::RemoteServer { .. } | Self::DuplicateTool(_) => None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServersConfig {
    mcp_servers: BTreeMap<String, ServerConfig>,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a server needs a \"command\", with optional \"args\" and \"env\""
)]
enum ServerConfig {
    Local {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    Remote {
        url: String,
    },
}

type Connection = RunningService<RoleClient, ClientConfig>;

/// Where to send a call: the position of the connection, and the tool's name on that server.
struct Route {
    connection: usize,
    tool: String,
}

/// The tools of every configured server, under names that are unique across servers.
#[derive(Default)]
pub struct ToolBox {
    connections: Vec<Connection>,
    routes: HashMap<String, Route>,
    definitions: Vec<ToolDefinition>,
}

impl ToolBox {
    /// Starts the servers listed in `mcp.json` in the current directory, if there is one.
    pub async fn open() -> Result<Self, McpError> {
        let mut toolbox = Self::default();
        let servers = read_config()?.mcp_servers;
        if servers.is_empty() {
            return Ok(toolbox);
        }
        let log = File::create(LOG_FILE).map_err(McpError::Log)?;
        for (server, config) in servers {
            let connection = connect(&server, config, &log).await?;
            toolbox.add(&server, connection).await?;
        }
        Ok(toolbox)
    }

    async fn add(&mut self, server: &str, connection: Connection) -> Result<(), McpError> {
        let tools = within(CONNECT_TIMEOUT, connection.list_all_tools())
            .await
            .map_err(|cause| McpError::Connection {
                server: server.to_string(),
                cause,
            })?;
        for tool in tools {
            let name = public_name(server, &tool.name);
            let route = Route {
                connection: self.connections.len(),
                tool: tool.name.to_string(),
            };
            if self.routes.insert(name.clone(), route).is_some() {
                return Err(McpError::DuplicateTool(name));
            }
            self.definitions.push(define(name, tool));
        }
        self.connections.push(connection);
        Ok(())
    }

    pub fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    pub fn contains(&self, name: &str) -> bool {
        self.routes.contains_key(name)
    }

    /// Calls a tool and describes the outcome for the model, including any failure,
    /// so that the model can react to it.
    pub async fn call(&self, name: &str, arguments: Map<String, Value>) -> String {
        self.call_within(CALL_TIMEOUT, name, arguments).await
    }

    async fn call_within(
        &self,
        timeout: Duration,
        name: &str,
        arguments: Map<String, Value>,
    ) -> String {
        let Some((connection, tool)) = self.routes.get(name).and_then(|route| {
            let connection = self.connections.get(route.connection)?;
            Some((connection, route.tool.clone()))
        }) else {
            return format!("Error: there is no tool named {name}.");
        };
        let request = CallToolRequestParams::new(tool).with_arguments(arguments);
        match within(timeout, connection.call_tool(request)).await {
            Ok(result) => describe(result),
            Err(error) => format!("Error: the call failed: {error}"),
        }
    }

    pub async fn close(self) {
        for connection in self.connections {
            // The program is ending, so there is nothing useful to do about a failure.
            let _ = connection.cancel().await;
        }
    }
}

fn read_config() -> Result<ServersConfig, McpError> {
    match fs::read_to_string(CONFIG_FILE) {
        Ok(contents) => serde_json::from_str(&contents).map_err(McpError::InvalidConfig),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ServersConfig::default()),
        Err(error) => Err(McpError::Unreadable(error)),
    }
}

async fn connect(server: &str, config: ServerConfig, log: &File) -> Result<Connection, McpError> {
    let failed = |cause| McpError::Connection {
        server: server.to_string(),
        cause,
    };
    match config {
        ServerConfig::Local { command, args, env } => {
            let mut command = Command::new(command);
            command
                .args(args)
                // The model's key is no business of the servers, unless configured in `env`.
                .env_remove("AGENT_API_KEY")
                .envs(env);
            // On the terminal, a server's log could bury or imitate an approval prompt.
            let log = log.try_clone().map_err(McpError::Log)?;
            let (process, _) = TokioChildProcess::builder(command)
                .stderr(log)
                .spawn()
                .map_err(|error| failed(error.into()))?;
            within(CONNECT_TIMEOUT, handshake(process))
                .await
                .map_err(failed)
        }
        ServerConfig::Remote { url } => Err(McpError::RemoteServer {
            server: server.to_string(),
            url,
        }),
    }
}

/// Opens an MCP session over any transport, with both current and older servers.
async fn handshake<T, E, A>(transport: T) -> Result<Connection, ClientInitializeError>
where
    T: IntoTransport<RoleClient, E, A>,
    E: Error + Send + Sync + 'static,
{
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
    )
    .serve_with_lifecycle(
        transport,
        ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::LATEST],
            legacy_version: None,
        },
    )
    .await
}

async fn within<T, E: Error + 'static>(
    timeout: Duration,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, Box<dyn Error>> {
    match time::timeout(timeout, work).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(format!("no reply after {} seconds", timeout.as_secs_f32()).into()),
    }
}

/// Builds a name the chat API accepts: up to 64 letters, digits, `_` and `-`.
fn public_name(server: &str, tool: &str) -> String {
    format!("{server}__{tool}")
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
            _ => '_',
        })
        .take(MAX_TOOL_NAME_CHARS)
        .collect()
}

fn define(name: String, tool: Tool) -> ToolDefinition {
    FunctionDefinition {
        name,
        description: tool.description.unwrap_or_default().into_owned(),
        parameters: tool.input_schema.as_ref().clone(),
    }
    .into()
}

fn describe(result: CallToolResult) -> String {
    let mut text = result
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.as_str(),
            _ => "[content that is not text was left out]",
        })
        .collect::<Vec<_>>()
        .join("\n");
    if let (true, Some(structured)) = (text.is_empty(), &result.structured_content) {
        text = structured.to_string();
    }
    if let Some((end, _)) = text.char_indices().nth(MAX_RESULT_CHARS) {
        text.truncate(end);
        text.push_str("\n[the rest of the result was cut off]");
    }
    if result.is_error == Some(true) {
        text.insert_str(0, "The tool reported an error: ");
    }
    text
}

#[cfg(test)]
mod tests {
    use rmcp::model::ServerCapabilities;
    use rmcp::model::{CallToolResponse, ListToolsResult, PaginatedRequestParams, ServerConfig};
    use rmcp::service::RequestContext;
    use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};

    use super::*;

    struct StuckServer;

    impl ServerHandler for StuckServer {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            let tool = Tool::new("wait", "Never finishes", Map::new());
            Ok(ListToolsResult::with_all_items(vec![tool]))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            std::future::pending().await
        }
    }

    // Connects in memory, which also shows that nothing past `connect` depends on a local process.
    #[tokio::test]
    async fn gives_up_on_a_call_that_never_finishes() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(async move { StuckServer.serve(server).await.unwrap().waiting().await });
        let mut toolbox = ToolBox::default();
        let connection = handshake(client).await.unwrap();
        toolbox.add("stuck", connection).await.unwrap();

        let result = toolbox
            .call_within(Duration::from_millis(100), "stuck__wait", Map::new())
            .await;

        assert_eq!(result, "Error: the call failed: no reply after 0.1 seconds");
    }

    #[test]
    fn cuts_off_a_very_long_result() {
        let text = "é".repeat(MAX_RESULT_CHARS + 1);

        let described = describe(CallToolResult::success(vec![ContentBlock::text(text)]));

        assert_eq!(described.matches('é').count(), MAX_RESULT_CHARS);
        assert!(described.ends_with("cut off]"));
    }

    #[test]
    fn mentions_content_that_is_not_text() {
        let image = ContentBlock::image("aGk=", "image/png");

        let described = describe(CallToolResult::success(vec![image]));

        assert!(described.contains("not text"));
    }

    #[test]
    fn builds_tool_names_the_chat_api_accepts() {
        assert_eq!(
            public_name("my server", "files.read"),
            "my_server__files_read"
        );
        assert_eq!(public_name("server", &"x".repeat(100)).len(), 64);
    }
}
