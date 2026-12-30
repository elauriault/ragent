//! Tools from MCP servers. Only `connect` knows how a server is reached, so
//! supporting remote servers means adding a transport there.

use std::collections::{BTreeMap, HashMap};
use std::error::Error as StdError;
use std::fs::{self, File};
use std::io;
use std::net::IpAddr;
use std::time::Duration;

use reqwest::{Client, Url, redirect};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ContentBlock,
    Implementation, ProtocolVersion, Tool,
};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService,
};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{IntoTransport, StreamableHttpClientTransport, TokioChildProcess};
use serde::Deserialize;
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::process::Command;
use tokio::time;

use crate::chat::{FunctionDefinition, Image, ToolDefinition, ToolResult};

const CONFIG_FILE: &str = "mcp.json";
const LOG_FILE: &str = "mcp.log";
// Generous, because launchers such as npx may download the server first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Keeps one very long page from crowding out the rest of the conversation.
const MAX_RESULT_CHARS: usize = 50_000;
/// Larger images take so long to upload and read that a proxy may give up.
const MAX_IMAGE_CHARS: usize = 5_000_000;
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const MAX_TOOL_NAME_CHARS: usize = 64;

type Cause = Box<dyn StdError + Send + Sync>;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("cannot read {CONFIG_FILE}")]
    Unreadable(#[source] io::Error),
    #[error("{CONFIG_FILE} is not valid")]
    InvalidConfig(#[source] serde_json::Error),
    #[error("cannot use MCP server {server:?} at {url}: remote servers are not supported yet")]
    RemoteServer { server: String, url: String },
    #[error("cannot start MCP server {server:?} (see {LOG_FILE})")]
    Connection {
        server: String,
        #[source]
        cause: Cause,
    },
    #[error("cannot reach MCP server {server:?} at {url}, is it running?")]
    Unreachable {
        server: String,
        url: String,
        #[source]
        cause: Cause,
    },
    #[error("two MCP tools are both named {0}")]
    DuplicateTool(String),
    #[error("cannot write {LOG_FILE}")]
    Log(#[source] io::Error),
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServersConfig {
    mcp_servers: BTreeMap<String, ServerConfig>,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a server needs a \"command\", with optional \"args\" and \"env\", or a \"url\""
)]
enum ServerConfig {
    Program {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    Listening {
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
    pub async fn call(&self, name: &str, arguments: Map<String, Value>) -> ToolResult {
        self.call_within(CALL_TIMEOUT, name, arguments).await
    }

    async fn call_within(
        &self,
        timeout: Duration,
        name: &str,
        arguments: Map<String, Value>,
    ) -> ToolResult {
        let Some((connection, tool)) = self.routes.get(name).and_then(|route| {
            let connection = self.connections.get(route.connection)?;
            Some((connection, route.tool.clone()))
        }) else {
            return format!("Error: there is no tool named {name}.").into();
        };
        let request = CallToolRequestParams::new(tool).with_arguments(arguments);
        match within(timeout, connection.call_tool(request)).await {
            Ok(result) => describe(result),
            Err(error) => format!("Error: the call failed: {error}").into(),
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
        ServerConfig::Program { command, args, env } => {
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
        ServerConfig::Listening { url } => {
            if !is_on_this_machine(&url) {
                return Err(McpError::RemoteServer {
                    server: server.to_string(),
                    url,
                });
            }
            let unreachable = |cause| McpError::Unreachable {
                server: server.to_string(),
                url: url.clone(),
                cause,
            };
            let client = Client::builder()
                // A proxy or a redirect could lead away from this machine.
                .no_proxy()
                .redirect(redirect::Policy::none())
                .build()
                .map_err(|error| unreachable(error.into()))?;
            let transport = StreamableHttpClientTransport::with_client(
                client,
                StreamableHttpClientTransportConfig::with_uri(url.as_str()),
            );
            within(CONNECT_TIMEOUT, handshake(transport))
                .await
                .map_err(unreachable)
        }
    }
}

fn is_on_this_machine(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse()
            .is_ok_and(|address: IpAddr| address.is_loopback())
}

/// Opens an MCP session over any transport, with both current and older servers.
async fn handshake<T, E, A>(transport: T) -> Result<Connection, ClientInitializeError>
where
    T: IntoTransport<RoleClient, E, A>,
    E: StdError + Send + Sync + 'static,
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

async fn within<T, E: StdError + Send + Sync + 'static>(
    timeout: Duration,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, Cause> {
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

fn describe(result: CallToolResult) -> ToolResult {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for block in result.content {
        match block {
            ContentBlock::Text(text) => texts.push(text.text),
            ContentBlock::Image(image) if !IMAGE_TYPES.contains(&image.mime_type.as_str()) => {
                texts.push(format!(
                    "[an image of type {} was left out]",
                    image.mime_type
                ));
            }
            ContentBlock::Image(image) if image.data.len() > MAX_IMAGE_CHARS => {
                texts.push("[an image was left out, because it is too large]".to_string());
            }
            ContentBlock::Image(image) => images.push(Image {
                media_type: image.mime_type,
                data: image.data,
            }),
            _ => texts.push("[content that is not text or an image was left out]".to_string()),
        }
    }
    let mut text = texts.join("\n");
    if let (true, Some(structured)) = (text.is_empty(), &result.structured_content) {
        text = structured.to_string();
    }
    if let Some((end, _)) = text.char_indices().nth(MAX_RESULT_CHARS) {
        text.truncate(end);
        // Lets the model continue from there, if the tool can start partway.
        text.push_str(&format!(
            "\n[only the first {MAX_RESULT_CHARS} characters are shown, the rest was cut off]"
        ));
    }
    if result.is_error == Some(true) {
        text.insert_str(0, "The tool reported an error: ");
    }
    ToolResult { text, images }
}

#[cfg(test)]
mod tests {
    use rmcp::model::ServerCapabilities;
    use rmcp::model::{CallToolResponse, ListToolsResult, PaginatedRequestParams, ServerConfig};
    use rmcp::service::RequestContext;
    use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
    use serde_json::json;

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

    #[test]
    fn recognises_addresses_of_this_machine() {
        for url in [
            "http://localhost:8000/mcp",
            "http://127.0.0.1:8000/mcp",
            "http://[::1]:8000/mcp",
        ] {
            assert!(is_on_this_machine(url), "{url}");
        }
        for url in [
            "https://example.com/mcp",
            "http://localhost.example.com/mcp",
            "http://localhost@example.com/mcp",
            "http://192.168.1.10/mcp",
            "http://0.0.0.0/mcp",
            "not a url",
        ] {
            assert!(!is_on_this_machine(url), "{url}");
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

        assert_eq!(
            result.text,
            "Error: the call failed: no reply after 0.1 seconds"
        );
    }

    #[test]
    fn keeps_a_long_article_whole() {
        let article = "é".repeat(45_000);

        let described = describe(CallToolResult::success(vec![ContentBlock::text(&article)]));

        assert_eq!(described.text, article);
    }

    #[test]
    fn cuts_off_a_very_long_result() {
        let text = "é".repeat(MAX_RESULT_CHARS + 1);

        let described = describe(CallToolResult::success(vec![ContentBlock::text(text)])).text;

        assert_eq!(described.matches('é').count(), MAX_RESULT_CHARS);
        assert!(described.ends_with("cut off]"));
        assert!(described.contains("the first 50000 characters"));
    }

    #[test]
    fn mentions_content_that_is_not_text_or_an_image() {
        let sound: ContentBlock = serde_json::from_value(
            json!({"type": "audio", "data": "aGk=", "mimeType": "audio/wav"}),
        )
        .unwrap();

        let described = describe(CallToolResult::success(vec![sound]));

        assert!(described.text.contains("not text"));
    }

    #[test]
    fn passes_on_only_images_that_the_model_can_take() {
        let large = "A".repeat(MAX_IMAGE_CHARS + 1);
        let blocks = vec![
            ContentBlock::image("aGk=", "image/png"),
            ContentBlock::image("aGk=", "image/svg+xml"),
            ContentBlock::image(large, "image/jpeg"),
        ];

        let described = describe(CallToolResult::success(blocks));

        assert_eq!(described.images.len(), 1);
        assert_eq!(described.images[0].media_type, "image/png");
        assert!(described.text.contains("image/svg+xml was left out"));
        assert!(described.text.contains("too large"));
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
