// SPDX-License-Identifier: AGPL-3.0-or-later
//! The single, harmless tool of the spike.
//!
//! One handler, registered once, served over both transports: the protocol
//! behaviour must not depend on how the client connected.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, schemars, tool, tool_handler, tool_router};

/// Name the client sees for this server.
pub const SERVER_NAME: &str = "solde-spike-s6";
/// Instructions shown by clients that support them.
pub const SERVER_INSTRUCTIONS: &str =
    "Feasibility spike for Solde's MCP server. The `ping` tool answers `pong` and touches no data.";

/// The MCP server handler. Stateless, so the Streamable HTTP transport can build
/// a fresh one per request without losing anything.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpikeTools;

impl SpikeTools {
    pub fn new() -> Self {
        Self
    }
}

/// Arguments of `ping`.
///
/// `echo` exists so a malformed call is rejectable: `{"echo": 42}` must fail
/// with a protocol error instead of being silently ignored.
#[derive(Debug, Clone, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct PingArgs {
    /// Text echoed back with the answer.
    pub echo: Option<String>,
}

#[tool_router]
impl SpikeTools {
    #[tool(
        description = "Answer `pong`, proving the MCP endpoint is reachable. Optionally echoes `echo`."
    )]
    fn ping(&self, Parameters(PingArgs { echo }): Parameters<PingArgs>) -> String {
        match echo {
            Some(echo) => format!("pong: {echo}"),
            None => "pong".to_owned(),
        }
    }
}

#[tool_handler]
impl ServerHandler for SpikeTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use rmcp::model::JsonObject;

    /// One client and one server in memory, over the generic async read/write
    /// transport: the same JSON-RPC exchange as stdio and HTTP, without a
    /// socket and without depending on either transport.
    ///
    /// Both sides are polled together: a server's `serve()` waits for the
    /// client's `initialize`, so awaiting the server first would deadlock.
    async fn pair() -> (
        rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
        rmcp::service::RunningService<rmcp::service::RoleServer, SpikeTools>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let (client_read, client_write) = tokio::io::split(client_io);

        let (client, server) = tokio::join!(
            ().serve((client_read, client_write)),
            SpikeTools::new().serve((server_read, server_write)),
        );
        (
            client.expect("the client starts"),
            server.expect("the server starts"),
        )
    }

    fn text_of(result: &rmcp::model::CallToolResult) -> &str {
        result
            .content
            .iter()
            .find_map(|block| block.as_text())
            .map(|text| text.text.as_str())
            .expect("a text block")
    }

    #[tokio::test]
    async fn the_ping_tool_is_listed_and_answered() {
        let (client, _server) = pair().await;

        let tools = client.list_all_tools().await.expect("tools/list");
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names, ["ping"]);

        let result = client
            .call_tool(CallToolRequestParams::new("ping"))
            .await
            .expect("tools/call ping");
        assert_eq!(text_of(&result), "pong");
    }

    #[tokio::test]
    async fn the_echo_argument_is_returned() {
        let (client, _server) = pair().await;

        let arguments = arguments(serde_json::json!({ "echo": "hello" }));
        let result = client
            .call_tool(CallToolRequestParams::new("ping").with_arguments(arguments))
            .await
            .expect("tools/call ping");
        assert_eq!(text_of(&result), "pong: hello");
    }

    #[tokio::test]
    async fn a_malformed_argument_is_a_tool_error_visible_to_the_caller() {
        let (client, _server) = pair().await;

        let arguments = arguments(serde_json::json!({ "echo": 42 }));
        let result = client
            .call_tool(CallToolRequestParams::new("ping").with_arguments(arguments))
            .await
            .expect("the call is answered");
        // rmcp reports a schema mismatch as a tool-level error, which the
        // client renders: better than an opaque protocol error.
        assert_eq!(result.is_error, Some(true));
        assert!(
            text_of(&result).contains("deserialize"),
            "{}",
            text_of(&result)
        );
    }

    #[tokio::test]
    async fn an_unknown_tool_is_a_protocol_error() {
        let (client, _server) = pair().await;

        client
            .call_tool(CallToolRequestParams::new("does-not-exist"))
            .await
            .expect_err("an unknown tool must be rejected");
    }

    fn arguments(value: serde_json::Value) -> JsonObject {
        value.as_object().cloned().expect("an object")
    }
}
