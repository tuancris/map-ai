//! `MapAI.exe --mcp-tools`: the MCP server agents start over stdio.
//!
//! It holds no secrets and makes no decisions. Handshake and the tool list
//! are answered here; each tool call is one request to the running Map AI
//! (see [`super::Hub`]), which asks the user and runs the command.

use super::{ENV, SERVER_NAME};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::TcpStream,
    sync::{Arc, Mutex},
    thread,
};

const INSTRUCTIONS: &str = "Các công cụ này chạy lệnh trên máy chủ SSH và cơ sở dữ liệu người dùng đã lưu trong Map AI. Mật khẩu do Map AI giữ, bạn chỉ cần gọi theo tên. Tin nhắn gửi từ máy tính: lệnh chạy ngay, không hỏi lại, nên trước khi xoá/sửa dữ liệu, khởi động lại dịch vụ hay làm việc khó hoàn tác mà người dùng chưa yêu cầu rõ, hãy hỏi họ trong chat. Tin nhắn gửi từ điện thoại: mỗi lệnh SSH và mỗi câu SQL phải được người dùng bấm cho phép (trừ SQL chỉ đọc khi họ đã bật tự chạy), nên có thể phải chờ. Hãy gom việc vào ít lệnh, nêu rõ mục đích, và không dùng ssh/psql/mysql trong terminal để vượt qua Map AI. Nếu người dùng từ chối, dừng lại và hỏi họ.";

fn tools() -> Value {
    json!([
        {
            "name": "ssh_list_hosts",
            "description": "Liệt kê các máy chủ SSH đã lưu trong Map AI (tên, user@địa chỉ). Không kết nối tới máy chủ.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "ssh_exec",
            "description": "Chạy lệnh trên máy chủ SSH đã lưu. Map AI mặc định chạy toàn bộ lệnh bằng sudo (hoặc chạy trực tiếp nếu phiên SSH đã là root). \
Hãy gọi công cụ để thực hiện thao tác được yêu cầu và dựa vào mã thoát, stdout và stderr để báo kết quả. Nếu thất bại, nêu lỗi cụ thể từ máy chủ. \
Với máy chỉ cho sudo một lệnh cụ thể, dùng sudo=false và gửi lệnh sudo -n cho đúng chương trình được phép. Với tin nhắn từ điện thoại, người dùng phải cho phép từng lệnh.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "host": {"type": "string", "description": "Tên máy chủ như trong ssh_list_hosts"},
                    "command": {"type": "string", "description": "Lệnh shell chạy trên máy chủ. Với sudo mặc định, gửi lệnh gốc, bỏ tiền tố sudo."},
                    "sudo": {"type": "boolean", "default": true, "description": "Mặc định true để Map AI nâng quyền cho cả lệnh. Dùng false để chạy theo tài khoản SSH hoặc gọi một lệnh sudo cụ thể theo sudoers."},
                    "timeout_sec": {"type": "integer", "description": "Giới hạn thời gian chạy (5–600 giây, mặc định 120)"}
                },
                "required": ["host", "command"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}
        },
        {
            "name": "db_list_connections",
            "description": "Liệt kê các kết nối cơ sở dữ liệu đã lưu trong Map AI (tên, loại, database mặc định). Không kết nối tới CSDL.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "db_query",
            "description": "Chạy SQL trên kết nối CSDL đã lưu. Với tin nhắn từ điện thoại, người dùng phải cho phép (SQL chỉ đọc có thể tự chạy nếu họ đã bật). \
Trả về tối đa 200 dòng, các cột cách nhau bằng tab. Một lần gọi nên là một câu lệnh.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connection": {"type": "string", "description": "Tên kết nối như trong db_list_connections"},
                    "database": {"type": "string", "description": "Database cần dùng; bỏ trống để dùng database mặc định"},
                    "sql": {"type": "string", "description": "Câu lệnh SQL"},
                    "timeout_sec": {"type": "integer", "description": "Giới hạn thời gian chạy (5–600 giây)"}
                },
                "required": ["connection", "sql"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}
        }
    ])
}

/// Runs until the agent closes stdin. Returns the process exit code.
pub fn serve() -> i32 {
    let Some((port, token)) = std::env::var(ENV)
        .ok()
        .and_then(|value| {
            let (port, token) = value.split_once(':')?;
            Some((port.parse::<u16>().ok()?, token.to_owned()))
        })
    else {
        eprintln!("Map AI tools: thiếu biến {ENV}.");
        return 2;
    };
    let out = Arc::new(Mutex::new(io::stdout()));
    let stdin = io::stdin();
    let mut workers = Vec::new();
    for line in BufReader::new(stdin.lock()).lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message.get("id").cloned().filter(|id| !id.is_null());
        let method = message["method"].as_str().unwrap_or_default();
        let Some(id) = id else {
            // Notifications (initialized, cancelled) need no answer.
            continue;
        };
        let reply = match method {
            "initialize" => {
                let version = message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18");
                Some(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": SERVER_NAME, "title": "Map AI", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Some(json!({})),
            "tools/list" => Some(json!({"tools": tools()})),
            "tools/call" => {
                // Calls can wait minutes for the user; answer them in parallel.
                let (out, token) = (Arc::clone(&out), token.clone());
                let params = message["params"].clone();
                let id = id.clone();
                workers.push(thread::spawn(move || {
                    let result = call(port, &token, &params);
                    write(&out, &json!({"jsonrpc": "2.0", "id": id, "result": result}));
                }));
                None
            }
            _ => {
                write(&out, &json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("Method not found: {method}")}}));
                None
            }
        };
        if let Some(result) = reply {
            write(&out, &json!({"jsonrpc": "2.0", "id": id, "result": result}));
        }
    }
    // stdin closed: the agent is gone, and so are the answers' readers.
    drop(workers);
    0
}

fn write(out: &Mutex<io::Stdout>, value: &Value) {
    let mut out = out.lock().unwrap_or_else(|p| p.into_inner());
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

/// One tool call → `{"content":[…], "isError": …}`.
fn call(port: u16, token: &str, params: &Value) -> Value {
    let (text, error) = match ask_hub(port, token, params) {
        Ok(reply) => (
            reply["text"].as_str().unwrap_or_default().to_owned(),
            reply["error"].as_bool().unwrap_or(true),
        ),
        Err(error) => (
            format!("Không liên lạc được với Map AI ({error}). Map AI phải đang mở trên máy tính."),
            true,
        ),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": error})
}

fn ask_hub(port: u16, token: &str, params: &Value) -> io::Result<Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    let request = json!({
        "token": token,
        "tool": params["name"],
        "args": params.get("arguments").cloned().unwrap_or_else(|| json!({})),
    });
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_match_the_hub() {
        let names: Vec<String> = tools()
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["ssh_list_hosts", "ssh_exec", "db_list_connections", "db_query"]);
    }
}
