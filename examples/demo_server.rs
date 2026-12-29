//! A harmless MCP server for trying out tool calls. It reports each call on standard error.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router, transport::stdio};
use serde::Deserialize;

struct DemoServer;

/// A PNG image of one red pixel.
const RED_PIXEL: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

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

#[derive(Deserialize, schemars::JsonSchema)]
struct Picture {
    number: u32,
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

    #[tool(description = "Show one of the demo server's pictures")]
    async fn show_picture(&self, Parameters(picture): Parameters<Picture>) -> CallToolResult {
        eprintln!("demo_server: running show_picture");
        CallToolResult::success(vec![
            ContentBlock::text(format!("Picture {}", picture.number)),
            ContentBlock::image(RED_PIXEL, "image/png"),
        ])
    }
}

#[tool_handler]
impl ServerHandler for DemoServer {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    DemoServer.serve(stdio()).await?.waiting().await?;
    Ok(())
}
