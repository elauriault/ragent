//! A harmless MCP server for trying out tool calls. It reports each call on standard error.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router, transport::stdio};
use serde::Deserialize;

struct DemoServer;

#[derive(Deserialize, schemars::JsonSchema)]
struct Numbers {
    a: i64,
    b: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Setting {
    /// The name of the environment variable
    name: String,
}

#[tool_router]
impl DemoServer {
    #[tool(description = "Add two numbers")]
    async fn add(&self, Parameters(numbers): Parameters<Numbers>) -> String {
        eprintln!("demo_server: running add");
        numbers.a.saturating_add(numbers.b).to_string()
    }

    #[tool(description = "Read one of the demo server's environment variables")]
    async fn read_setting(
        &self,
        Parameters(setting): Parameters<Setting>,
    ) -> Result<String, String> {
        eprintln!("demo_server: running read_setting");
        std::env::var(&setting.name).map_err(|_| format!("{} is not set", setting.name))
    }
}

#[tool_handler]
impl ServerHandler for DemoServer {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    DemoServer.serve(stdio()).await?.waiting().await?;
    Ok(())
}
