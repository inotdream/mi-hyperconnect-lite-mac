//! MCP stdio adapter. Discovery and capabilities are local; only a validated
//! tools/call crosses the authenticated daemon connection.
use crate::ipc;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::SocketAddrV4, path::PathBuf};
use tokio::io::{AsyncWriteExt, BufReader};

pub type Reply = tokio::sync::oneshot::Sender<Result<Value>>;

#[derive(Debug, Serialize, Deserialize)]
pub struct McpDaemonRequest {
    pub peer: Option<SocketAddrV4>,
    pub tool: Tool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Key {
    Back,
    Home,
    Recents,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Tool {
    ListDevices {},
    PhoneScreenshot {
        wait_ms: Option<f64>,
    },
    PhoneTap {
        x: f64,
        y: f64,
    },
    PhoneLongPress {
        x: f64,
        y: f64,
        duration_ms: Option<f64>,
    },
    PhoneSwipe {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: Option<f64>,
        steps: Option<f64>,
    },
    PhoneNav {
        key: Key,
    },
    PhoneSetClipboard {
        text: String,
    },
    PhoneSendFile {
        paths: Vec<PathBuf>,
    },
    PhoneStopMirror {},
}

impl McpDaemonRequest {
    fn parse(mut params: Value) -> Result<Self> {
        let name = params["name"].as_str().context("缺少工具名称")?.to_owned();
        let mut args = params
            .get_mut("arguments")
            .map(Value::take)
            .unwrap_or_else(|| json!({}));
        let fields = args.as_object_mut().context("arguments 必须是对象")?;
        let peer = fields
            .remove("peer")
            .map(serde_json::from_value)
            .transpose()
            .context("peer 必须是 list_devices 返回的 ip:port")?;
        ensure!(!fields.values().any(Value::is_null), "参数不能为空值");
        let mut tool = serde_json::from_value(json!({"name":name, "arguments":args}))?;
        match &mut tool {
            Tool::ListDevices {} | Tool::PhoneSetClipboard { .. } => {
                ensure!(peer.is_none(), "该工具不接受 peer 参数");
            }
            Tool::PhoneSendFile { paths } => {
                ensure!(
                    (1..=crate::daemon::MAX_FILES).contains(&paths.len()),
                    "请选择 1 至 {} 个文件",
                    crate::daemon::MAX_FILES
                );
                for path in paths {
                    ensure!(!path.as_os_str().is_empty(), "文件路径不能为空");
                    // Relative paths belong to the MCP client, not the .app daemon.
                    *path = std::path::absolute(&*path)?;
                }
            }
            _ => {}
        }
        Ok(Self { peer, tool })
    }
}

fn tools() -> Value {
    fn tool(name: &str, description: &str, mut properties: Value, required: &[&str]) -> Value {
        if !matches!(name, "list_devices" | "phone_set_clipboard") {
            properties["peer"] = json!({
                "type":"string", "description":"list_devices 返回的 ip:port；仅一台设备已连接时可省略"
            });
        }
        json!({"name":name, "description":description, "inputSchema":{
            "type":"object", "properties":properties, "required":required, "additionalProperties":false
        }})
    }
    let coordinate = json!({"type":"number","minimum":0});
    json!([
        tool(
            "list_devices",
            "列出已发现和已连接设备及当前可用能力。蓝牙设备的 peer 仅作标识，IP 可能是占位地址。",
            json!({}),
            &[]
        ),
        tool(
            "phone_screenshot",
            "获取当前画面的 JPEG 及像素尺寸。首次投屏需在手机上确认。",
            json!({
                "wait_ms":{"type":"number","default":5000,"description":"等待首帧的毫秒数，最多 15000"}
            }),
            &[]
        ),
        tool(
            "phone_tap",
            "点击。坐标均在 0 到 1 时使用比例，否则使用截图像素，原点在左上角。",
            json!({
                "x":coordinate,"y":coordinate
            }),
            &["x", "y"]
        ),
        tool(
            "phone_long_press",
            "长按，坐标同 phone_tap，时长限制为 100–3000 毫秒。",
            json!({
                "x":coordinate,"y":coordinate,"duration_ms":{"type":"number","default":600}
            }),
            &["x", "y"]
        ),
        tool(
            "phone_swipe",
            "从起点滑到终点。所有坐标使用同一单位：比例或截图像素。",
            json!({
                "x1":coordinate,"y1":coordinate,"x2":coordinate,"y2":coordinate,
                "duration_ms":{"type":"number","default":300},"steps":{"type":"number","default":10}
            }),
            &["x1", "y1", "x2", "y2"]
        ),
        tool(
            "phone_nav",
            "发送返回、主页或多任务导航键。",
            json!({
                "key":{"type":"string","enum":["back","home","recents"]}
            }),
            &["key"]
        ),
        tool(
            "phone_set_clipboard",
            "改写 Mac 剪贴板并向所有已开启同步的设备广播文字（含蓝牙）。",
            json!({
                "text":{"type":"string","minLength":1}
            }),
            &["text"]
        ),
        tool(
            "phone_send_file",
            "通过当前 Wi-Fi 连接发送本机文件，等待发送结果。",
            json!({
                "paths":{"type":"array","items":{"type":"string","minLength":1},"minItems":1,"maxItems":crate::daemon::MAX_FILES}
            }),
            &["paths"]
        ),
        tool(
            "phone_stop_mirror",
            "关闭该设备的 MCP 投屏并释放解码器，不断开手机连接。",
            json!({}),
            &[]
        )
    ])
}

pub fn text(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}

fn tool_error(message: String) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":message}]})
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn respond(line: &str) -> Option<Value> {
    let Ok(mut request) = serde_json::from_str::<Value>(line) else {
        return Some(rpc_error(Value::Null, -32700, "Parse error"));
    };
    if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    // Never execute a side effect or write a response for a notification.
    let id = request.get("id")?.clone();
    if !id.is_string() && !id.is_number() {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let params = request
        .get_mut("params")
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Some(rpc_error(id, -32602, "Invalid params"));
    }
    let result = match request["method"].as_str()? {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or("2025-11-25");
            json!({
                "protocolVersion":version,
                "capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"mi-hyperconnect","version":env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let req = match McpDaemonRequest::parse(params) {
                Ok(req) => req,
                Err(e) => return Some(rpc_error(id, -32602, &e.to_string())),
            };
            match tokio::task::spawn_blocking(move || ipc::request_mcp(req)).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => tool_error(e.to_string()),
                Err(_) => tool_error("后台通信任务中断".into()),
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub async fn run_stdio_server() -> Result<()> {
    let mut input = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    while let Some(line) = ipc::read_line_limited(&mut input, ipc::MAX_MCP_LINE_BYTES).await? {
        if let Some(response) = respond(&line).await {
            let mut bytes = serde_json::to_vec(&response)?;
            bytes.push(b'\n');
            output.write_all(&bytes).await?;
            output.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handshake_notifications_ping_and_methods_are_local() {
        let init = respond(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).await.unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(
            respond(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none()
        );
        let ping = respond(r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#)
            .await
            .unwrap();
        assert_eq!(ping, json!({"jsonrpc":"2.0","id":"p","result":{}}));
        let bad = respond(r#"{"jsonrpc":"2.0","id":9,"method":"other"}"#)
            .await
            .unwrap();
        assert_eq!(bad["error"]["code"], -32601);
        assert_eq!(respond("{").await.unwrap()["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn listed_tools_accept_their_required_arguments_and_reject_typos() {
        let list = respond(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9);
        for tool in tools {
            let schema = &tool["inputSchema"];
            let mut args = json!({});
            for key in schema["required"].as_array().unwrap() {
                let key = key.as_str().unwrap();
                args[key] = match key {
                    "key" => json!("back"),
                    "text" => json!("你好"),
                    "paths" => json!(["/tmp/test.txt"]),
                    _ => json!(0.5),
                };
            }
            if schema["properties"]["peer"].is_object() {
                args["peer"] = json!("127.0.0.1:1234");
            }
            let req = json!({"name":tool["name"], "arguments":args});
            let parsed = McpDaemonRequest::parse(req).unwrap();
            assert_eq!(
                serde_json::to_value(parsed.tool).unwrap()["name"],
                tool["name"]
            );
        }
        for bad in [
            json!({"name":"phone_send_file","arguments":{"paths":[""]}}),
            json!({"name":"phone_tap","arguments":{"x":3}}),
            json!({"name":"phone_nav","arguments":{"key":"bad"}}),
            json!({"name":"phone_set_clipboard","arguments":{"text":"ok","peer":"127.0.0.1:1"}}),
            json!({"name":"phone_stop_mirror","arguments":{"pear":"127.0.0.1:1"}}),
        ] {
            assert!(McpDaemonRequest::parse(bad).is_err());
        }
    }
}
