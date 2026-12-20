//! Scripted loopback wire fixture. Exercise selection, live registration,
//! response validation and the real core queues without downloading models.
use super::*;
use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

pub const STANDARD: &str = "ggml-org/embeddinggemma-300M-GGUF";
pub const HQ: &str = "Qwen3-Embedding-4B-GGUF";
pub const HQ_8B: &str = "Qwen3-Embedding-8B-GGUF";
pub const RANK: &str = "bge-reranker-v2-m3-GGUF";

fn model(id: &str) -> Value {
    let id = id.trim_start_matches("user.");
    let checkpoint = match id {
        STANDARD => "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
        HQ => "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf",
        HQ_8B => "Qwen/Qwen3-Embedding-8B-GGUF:Qwen3-Embedding-8B-Q8_0.gguf",
        RANK => "weights",
        _ => panic!("unexpected registration: {id}"),
    };
    let label = if id == RANK {
        "reranking"
    } else {
        "embeddings"
    };
    json!({"id":id,"recipe":"llamacpp","labels":[label],"checkpoint":checkpoint,
        "source":"huggingface","downloaded":true,"components":[]})
}

fn respond(
    path: &str,
    mut body: Value,
    loaded: &mut Vec<Value>,
    calls: &Mutex<Vec<String>>,
) -> Value {
    match path {
        "/v1/models?show_all=true" => {
            json!({"data":[model(STANDARD),model(HQ),model(HQ_8B),model(RANK)]})
        }
        "/v1/system-info" => {
            json!({"devices":{"cpu":{"available":true,"family":"x86_64"},"amd_gpu":[{"available":true,"family":"gfx1151"}]},
            "recipes":{"llamacpp":{"backends":{"cpu":{"devices":["cpu"],"state":"installed"},"vulkan":{"devices":["amd_gpu"],"state":"installed"}}}}})
        }
        "/v1/health" => {
            json!({"status":"ok","max_models":{"embedding":2},"all_models_loaded":loaded})
        }
        "/v1/load" => {
            let name = body.as_object_mut().unwrap().remove("model_name").unwrap();
            let row = model(name.as_str().unwrap());
            let device = if body["llamacpp_backend"] == "vulkan" {
                "gpu"
            } else {
                "cpu"
            };
            let kind = if name == RANK {
                "reranking"
            } else {
                "embedding"
            };
            loaded.retain(|r| r["model_name"] != name);
            loaded.push(json!({"model_name":name,"checkpoint":row["checkpoint"],"recipe":"llamacpp","device":device,"type":kind,"recipe_options":body}));
            json!({"status":"success","model_name":name,"recipe":"llamacpp","checkpoint":row["checkpoint"]})
        }
        "/v1/embeddings" => {
            let id = body["model"].as_str().unwrap();
            calls.lock().unwrap().push(id.to_owned());
            let input = &body["input"];
            let texts = input
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(input));
            let data = texts
                .iter()
                .enumerate()
                .map(|(i, text)| {
                    let mut embedding = vec![
                        0.;
                        if id == HQ_8B {
                            4096
                        } else if id == HQ {
                            u_forge_core::HIGH_QUALITY_EMBEDDING_DIMENSIONS
                        } else {
                            768
                        }
                    ];
                    let text = text.as_str().unwrap();
                    // Opposite first hits in each lane; a lexical or merged answer is detectable.
                    let second = text.contains("sailors") || (id == HQ && text == "hide");
                    embedding[usize::from(second)] = 1.;
                    json!({"index":i,"object":"embedding","embedding":embedding})
                })
                .collect::<Vec<_>>();
            json!({"model":id,"object":"list","data":data,"usage":{"prompt_tokens":1,"total_tokens":1}})
        }
        "/v1/rerank" => {
            calls.lock().unwrap().push(RANK.to_owned());
            assert_eq!(body["documents"], json!(["red", "green"]));
            let best = if body["query"] == "malformed" { 0 } else { 1 };
            json!({"results":[{"index":0,"relevance_score":0.1},{"index":best,"relevance_score":0.9}]})
        }
        _ => model(
            &path
                .strip_prefix("/v1/models/")
                .unwrap_or(path)
                .replace("%2F", "/")
                .replace("%2f", "/"),
        ),
    }
}

pub struct Fixture {
    address: std::net::SocketAddr,
    calls: Arc<Mutex<Vec<String>>>,
    server: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    pub fn start() -> Self {
        // The mapped address exercises the former hostname veto without DNS
        // or LAN traffic. Keep the wire test usable on IPv4-only hosts too.
        let listener = TcpListener::bind("[::ffff:127.0.0.1]:0")
            .or_else(|_| TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let server = thread::spawn(move || {
            let mut loaded = Vec::new();
            for socket in listener.incoming() {
                let mut reader = BufReader::new(socket.unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let path = line.split_whitespace().nth(1).unwrap();
                let mut length = 0;
                for header in reader.by_ref().lines().map(Result::unwrap) {
                    if header.is_empty() {
                        break;
                    }
                    if let Some(len) = header.to_lowercase().strip_prefix("content-length: ") {
                        length = len.parse().unwrap();
                    }
                }
                let mut data = vec![0; length];
                reader.read_exact(&mut data).unwrap();
                let body = if length == 0 {
                    Value::Null
                } else {
                    serde_json::from_slice(&data).unwrap()
                };
                let reply = respond(path, body, &mut loaded, &log).to_string();
                write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",reply.len(),reply).unwrap();
            }
        });
        Self {
            address,
            calls,
            server: Some(server),
        }
    }

    pub fn client(&self, root: &Path, config: &Path, create: bool) -> Client {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("LEMONADE_URL", format!("http://{}", self.address))
            .arg("--inference")
            .arg("--config")
            .arg(config)
            .arg(if create {
                "--create-workspace"
            } else {
                "--workspace"
            })
            .arg(root);
        Client::spawn(cmd, false)
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        let result = self.server.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}
