//! An MCP server with one tool, which runs a Python program in a Docker container.

mod sandbox;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Map, Value, json};

use sandbox::Sandbox;

const TOOL: &str = "run_python";

struct SandboxServer {
    sandbox: Sandbox,
}

impl ServerHandler for SandboxServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = Tool::new(TOOL, self.sandbox.description(), input_schema());
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != TOOL {
            let problem = format!("there is no tool named {}", request.name);
            return Err(ErrorData::invalid_params(problem, None));
        }
        let arguments = request.arguments.unwrap_or_default();
        let Some(code) = arguments.get("code").and_then(Value::as_str) else {
            let problem = "\"code\" must be a string";
            return Err(ErrorData::invalid_params(problem, None));
        };
        let result = match self.sandbox.run(code).await {
            Ok(output) => CallToolResult::success(vec![ContentBlock::text(output)]),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        Ok(result.into())
    }
}

fn input_schema() -> Map<String, Value> {
    let schema = json!({
        "type": "object",
        "properties": {"code": {"type": "string", "description": "The Python program"}},
        "required": ["code"]
    });
    schema.as_object().cloned().unwrap_or_default()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let server = SandboxServer {
        sandbox: Sandbox::new(),
    };
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
}
