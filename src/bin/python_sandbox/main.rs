//! An MCP server that runs Python programs in a Docker container, and shows images from the web.

mod download;
mod sandbox;

use std::env;
use std::path::PathBuf;

use anyhow::{Context, ensure};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Map, Value, json};

use download::Downloader;
use sandbox::{Folder, Image, Sandbox};

const RUN_PYTHON: &str = "run_python";
const VIEW_IMAGE: &str = "view_image";

struct SandboxServer {
    sandbox: Sandbox,
    downloader: Downloader,
}

impl SandboxServer {
    async fn run_python(&self, code: &str) -> anyhow::Result<Vec<ContentBlock>> {
        let output = self.sandbox.run(code).await?;
        let mut content = vec![ContentBlock::text(output.text)];
        content.extend(output.images.into_iter().map(image_block));
        Ok(content)
    }

    async fn view_image(&self, url: &str) -> anyhow::Result<Vec<ContentBlock>> {
        let file = self.downloader.download(url).await?;
        let image = self.sandbox.show(&file).await?;
        Ok(vec![
            ContentBlock::text("[1 image shown]"),
            image_block(image),
        ])
    }
}

fn image_block(image: Image) -> ContentBlock {
    ContentBlock::image(image.data, image.media_type)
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
        let tools = vec![
            Tool::new(
                RUN_PYTHON,
                self.sandbox.description(),
                input_schema("code", "The Python program"),
            ),
            Tool::new(
                VIEW_IMAGE,
                "Look at an image on the web, such as a photo, a chart or a scanned page. Give \
                 the address of the image itself, not of a page that contains it. Large images \
                 are made smaller, and only the first frame of an animation is shown. Programs \
                 in the sandbox cannot use the image.",
                input_schema("url", "The address of the image"),
            ),
        ];
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        let text = |name: &str| {
            let problem = || format!("{name:?} must be a string");
            arguments
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| ErrorData::invalid_params(problem(), None))
        };
        let content = match request.name.as_ref() {
            RUN_PYTHON => self.run_python(text("code")?).await,
            VIEW_IMAGE => self.view_image(text("url")?).await,
            name => {
                let problem = format!("there is no tool named {name}");
                return Err(ErrorData::invalid_params(problem, None));
            }
        };
        let result = match content {
            Ok(content) => CallToolResult::success(content),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
        };
        Ok(result.into())
    }
}

/// Describes the only argument of a tool, a string.
fn input_schema(name: &str, description: &str) -> Map<String, Value> {
    let schema = json!({
        "type": "object",
        "properties": {name: {"type": "string", "description": description}},
        "required": [name]
    });
    schema.as_object().cloned().unwrap_or_default()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut arguments = env::args_os().skip(1);
    let folder = match arguments.next() {
        Some(path) => {
            let path = PathBuf::from(path);
            let folder = Folder::open(&path)
                .with_context(|| format!("cannot use the folder {}", path.display()))?;
            Some(folder)
        }
        None => None,
    };
    ensure!(
        arguments.next().is_none(),
        "usage: python_sandbox [folder that programs can read]"
    );
    let server = SandboxServer {
        sandbox: Sandbox::new(folder),
        downloader: Downloader::new()?,
    };
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rmcp::model::ClientConfig;

    use super::*;

    /// Calls a tool of a server that may only download from the mock server.
    async fn call(tool: &'static str, arguments: Value) -> CallToolResult {
        let (client, server) = tokio::io::duplex(4096);
        let sandbox_server = SandboxServer {
            sandbox: sandbox::tests::sandbox(),
            downloader: Downloader::with_allowed(download::is_mock).unwrap(),
        };
        tokio::spawn(async move {
            let running = sandbox_server.serve(server).await.unwrap();
            running.waiting().await
        });
        let client = ClientConfig::default().serve(client).await.unwrap();
        let arguments = arguments.as_object().cloned().unwrap();
        let request = CallToolRequestParams::new(tool).with_arguments(arguments);
        client.call_tool(request).await.unwrap()
    }

    #[tokio::test]
    async fn shows_an_image_from_the_web() {
        let image = b"echo image:image/png:aGk= >&2";
        let reply = download::reply("200 OK", "Content-Type: image/png", image);
        let url = download::serve(vec![reply]).unwrap();

        let result = call(VIEW_IMAGE, json!({"url": url})).await;

        assert_ne!(result.is_error, Some(true));
        let expected = vec![
            ContentBlock::text("[1 image shown]"),
            ContentBlock::image("aGk=", "image/png"),
        ];
        assert_eq!(json!(result.content), json!(expected));
    }

    #[tokio::test]
    async fn explains_why_an_image_is_not_shown() {
        let result = call(VIEW_IMAGE, json!({"url": "http://127.0.0.2/a.png"})).await;

        assert_eq!(result.is_error, Some(true));
        let expected =
            ContentBlock::text("127.0.0.2 is not on the public internet, so it is not opened");
        assert_eq!(json!(result.content), json!([expected]));
    }

    #[tokio::test]
    async fn runs_a_program() {
        let result = call(RUN_PYTHON, json!({"code": "echo hello"})).await;

        assert_eq!(
            json!(result.content),
            json!([ContentBlock::text("hello\n")])
        );
    }
}
