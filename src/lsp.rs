//! Each server has one writer, a continuously drained stdout and its own
//! request ID space. No MCP IDs cross into the language server.
use crate::tools::{Language, Query, file_uri};
use anyhow::{Context, Result, bail, ensure};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, io};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

const LIMIT: Duration = Duration::from_secs(40);
type Reply = oneshot::Sender<Result<Value>>;

struct Worker {
    pid: u32,
    calls: mpsc::Sender<(Query, Reply)>,
    // Dropping the worker also interrupts initialization and indexing.
    _stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

#[derive(Clone)]
pub struct Pool {
    pub root: Arc<PathBuf>,
    workers: Arc<Mutex<BTreeMap<&'static str, Worker>>>,
}

impl Pool {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: Arc::new(root),
            workers: Arc::default(),
        }
    }

    pub fn status(&self) -> Value {
        let workers = self.workers.lock().unwrap();
        let servers: BTreeMap<_, _> = workers
            .iter()
            .filter(|(_, w)| !w.calls.is_closed())
            .map(|(key, w)| (*key, w.pid))
            .collect();
        json!({"root":dunce::simplified(&self.root),"broker_pid":std::process::id(),"servers":servers})
    }

    pub async fn request(&self, query: Query) -> Result<Value> {
        let key = query.language.server;
        let (reply, result) = oneshot::channel();
        {
            let mut workers = self.workers.lock().unwrap();
            if workers.get(key).is_none_or(|w| w.calls.is_closed()) {
                workers.insert(key, Worker::start(&self.root, &query.language)?);
            }
            workers[key]
                .calls
                .try_send((query, reply))
                .map_err(|_| anyhow::anyhow!("{key} busy or stopped, retry"))?;
        }
        result
            .await
            .with_context(|| format!("{key} stopped before replying"))?
    }

    pub async fn shutdown(self) {
        let workers = std::mem::take(&mut *self.workers.lock().unwrap());
        // Drop all senders first, so slow servers shut down in parallel.
        let tasks: Vec<_> = workers.into_values().map(|w| w.task).collect();
        for task in tasks {
            let _ = task.await;
        }
    }
}

fn executable(key: &str) -> Result<PathBuf> {
    let var = format!(
        "STRUCTURED_TOOLS_{}",
        key.replace('-', "_").to_ascii_uppercase()
    );
    if let Some(path) = env::var_os(&var) {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "{var} must be an absolute executable path"
        );
        return Ok(path);
    }
    // Resolve before setting the child's working directory. Don't implicitly
    // pick up binaries from a repository on Windows.
    let path = env::var_os("PATH").unwrap_or_default();
    for dir in env::split_paths(&path).filter(|dir| dir.is_absolute()) {
        for suffix in if cfg!(windows) {
            &[".exe", ".cmd", ".bat"][..]
        } else {
            &[""][..]
        } {
            let file = dir.join(format!("{key}{suffix}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if !file
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                {
                    continue;
                }
            }
            if file.is_file() {
                return Ok(file);
            }
        }
    }
    bail!("cannot find {key} on PATH. Install it or set {var} to its absolute path")
}

impl Worker {
    fn start(root: &Path, lang: &Language) -> Result<Self> {
        let key = lang.server;
        let folder = json!({"uri":file_uri(root)?,"name":root.file_name().unwrap_or_default().to_string_lossy()});
        let program = executable(key)?;
        let mut cmd = Command::new(&program);
        cmd.args(lang.args)
            .current_dir(dunce::simplified(root))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut cmd = CommandWrap::from(cmd);
        cmd.wrap(KillOnDrop);
        #[cfg(windows)]
        cmd.wrap(process_wrap::tokio::CreationFlags(0x08000000))
            .wrap(process_wrap::tokio::JobObject);
        #[cfg(unix)]
        cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(target_os = "linux")]
        cmd.wrap(process_wrap::tokio::PropagateThreadDeath::default());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", program.display()))?;
        let pid = child.id().context("missing child PID")?;
        let (calls, mut queue) = mpsc::channel(crate::MAX_CLIENTS);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut stderr = child.stderr().take().unwrap();
            let log = tokio::spawn(async move {
                let mut tail = Vec::new();
                let mut chunk = [0; 4096];
                while let Ok(n) = stderr.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    tail.extend_from_slice(&chunk[..n]);
                    tail.drain(..tail.len().saturating_sub(4096));
                }
                String::from_utf8_lossy(&tail).trim().to_owned()
            });
            let mut session = Session::new(child.as_mut(), folder);
            let outcome = session.run(&mut queue, stopped).await;
            drop(session.input);
            queue.close();
            if let Err(err) = outcome {
                let _ = child.start_kill();
                let mut message = format!("{key} ({}): {err:#}", program.display());
                if let Ok(Ok(tail)) = timeout(Duration::from_millis(300), log).await
                    && !tail.is_empty()
                {
                    message.push('\n');
                    message.push_str(&tail);
                }
                for (_, p) in session.pending {
                    let _ = p.reply.send(Err(anyhow::anyhow!("{message}")));
                }
                while let Some((_, reply)) = queue.recv().await {
                    let _ = reply.send(Err(anyhow::anyhow!("{message}")));
                }
            }
            if timeout(Duration::from_secs(1), child.wait()).await.is_err() {
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(1), child.wait()).await;
            }
        });
        Ok(Self {
            pid,
            calls,
            task,
            _stop: stop,
        })
    }
}

struct Pending {
    uri: String,
    reply: Reply,
    deadline: Instant,
}

struct Session {
    input: ChildStdin,
    messages: mpsc::Receiver<Result<Value>>,
    folder: Value,
    pending: BTreeMap<u64, Pending>,
    // Only keep snapshots while a request is actually using the file.
    documents: HashMap<String, Arc<String>>,
    indexing: bool,
    request_limit: Duration,
}

impl Session {
    fn new(child: &mut dyn ChildWrapper, folder: Value) -> Self {
        let mut reader = BufReader::new(child.stdout().take().unwrap());
        let (tx, messages) = mpsc::channel(8);
        // read_exact is not cancellation safe. Finish each frame outside select!.
        tokio::spawn(async move {
            loop {
                let frame = read_frame(&mut reader).await;
                let failed = frame.is_err();
                if tx.send(frame).await.is_err() || failed {
                    break;
                }
            }
        });
        Self {
            input: child.stdin().take().unwrap(),
            messages,
            folder,
            pending: BTreeMap::new(),
            documents: HashMap::new(),
            indexing: false,
            request_limit: env::var("STRUCTURED_TOOLS_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|v| (1..=90).contains(v))
                .map(Duration::from_secs)
                .unwrap_or(LIMIT),
        }
    }

    async fn send(&mut self, mut msg: Value) -> Result<()> {
        msg["jsonrpc"] = json!("2.0");
        let body = serde_json::to_vec(&msg)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        timeout(Duration::from_secs(5), async {
            self.input.write_all(header.as_bytes()).await?;
            self.input.write_all(&body).await
        })
        .await
        .context("language server stopped reading")??;
        Ok(())
    }

    async fn initialize(&mut self) -> Result<()> {
        self.send(json!({"id":0,"method":"initialize","params":{
            "processId":std::process::id(),"rootUri":self.folder["uri"],
            "workspaceFolders":[self.folder],
            "capabilities":{
                "experimental":{"serverStatusNotification":true},
                "workspace":{"workspaceFolders":true,"configuration":true},
                "textDocument":{"documentSymbol":{"hierarchicalDocumentSymbolSupport":true}},
                "general":{"positionEncodings":["utf-16"]}
            }
        }}))
        .await?;
        let rust_analyzer = loop {
            let msg = self.messages.recv().await.context("server exited")??;
            if msg.get("method").is_some() {
                self.server_request(&msg).await?;
            } else if msg["id"] == 0 {
                ensure!(
                    msg["error"].is_null(),
                    "initialize failed: {}",
                    msg["error"]
                );
                break msg["result"]["serverInfo"]["name"] == "rust-analyzer";
            }
        };
        self.send(json!({"method":"initialized","params":{}}))
            .await?;
        // rust-analyzer can answer semantic queries with empty results before
        // Cargo has loaded. Older servers may not send this extension at all.
        if rust_analyzer {
            let first = Instant::now() + Duration::from_secs(1);
            while let Ok(msg) = tokio::time::timeout_at(first, self.messages.recv()).await {
                let msg = msg.context("server exited")??;
                self.server_request(&msg).await?;
                if msg["method"] == "experimental/serverStatus" {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn server_request(&mut self, msg: &Value) -> Result<()> {
        if msg.get("method").is_none() {
            return Ok(());
        }
        if msg["method"] == "experimental/serverStatus" {
            self.indexing = msg["params"]["quiescent"] == false;
        }
        let Some(id) = msg.get("id") else {
            return Ok(());
        };
        let result = match msg["method"].as_str().unwrap_or_default() {
            "workspace/configuration" => {
                let n = msg["params"]["items"].as_array().map_or(0, Vec::len);
                json!(vec![Value::Null; n])
            }
            "workspace/workspaceFolders" => json!([self.folder]),
            "window/workDoneProgress/create"
            | "window/showMessageRequest"
            | "workspace/diagnostic/refresh" => Value::Null,
            "workspace/applyEdit" => json!({"applied":false,"failureReason":"preview only"}),
            _ => return self
                .send(
                    json!({"id":id,"error":{"code":-32601,"message":"Unsupported client method"}}),
                )
                .await,
        };
        self.send(json!({"id":id,"result":result})).await
    }

    async fn close_document(&mut self, uri: &str) -> Result<()> {
        self.documents.remove(uri);
        self.send(json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}}))
            .await
    }

    async fn dispatch(&mut self, id: u64, q: Query, reply: Reply) -> Result<()> {
        let uri = q.uri;
        if self.documents.get(&uri).is_some_and(|text| text != &q.text) {
            let _ = reply.send(Err(anyhow::anyhow!(
                "file changed during another query, retry"
            )));
            return Ok(());
        }
        self.pending.insert(
            id,
            Pending {
                uri: uri.clone(),
                reply,
                deadline: Instant::now() + self.request_limit,
            },
        );
        if !self.documents.contains_key(&uri) {
            self.send(
                json!({"method":"textDocument/didOpen","params":{"textDocument":{
                    "uri":uri,"languageId":q.language.id,"version":1,"text":q.text.as_str()
                }}}),
            )
            .await?;
            self.documents.insert(uri, q.text);
        }
        self.send(json!({"id":id,"method":q.method,"params":q.params}))
            .await
    }

    async fn receive(&mut self, mut msg: Value) -> Result<()> {
        if msg.get("method").is_some() {
            return self.server_request(&msg).await;
        }
        if let Some(id) = msg["id"].as_u64() {
            let result = if msg["error"].is_null() {
                Ok(msg["result"].take())
            } else {
                Err(anyhow::anyhow!("LSP error: {}", msg["error"]))
            };
            self.finish(id, result).await?;
        }
        Ok(())
    }

    async fn finish(&mut self, id: u64, result: Result<Value>) -> Result<()> {
        if let Some(p) = self.pending.remove(&id) {
            let _ = p.reply.send(result);
            if !self.pending.values().any(|other| other.uri == p.uri) {
                self.close_document(&p.uri).await?;
            }
        }
        Ok(())
    }

    async fn run(
        &mut self,
        queue: &mut mpsc::Receiver<(Query, Reply)>,
        mut stopped: oneshot::Receiver<()>,
    ) -> Result<()> {
        tokio::select! {
            _ = &mut stopped => bail!("shutdown during initialization"),
            result = timeout(LIMIT, self.initialize()) => result.context("initialize timed out")??,
        }
        let mut next = 1u64;
        let warmup = Instant::now() + Duration::from_secs(25);
        let mut ready = !self.indexing;
        loop {
            ready |= !self.indexing;
            let waiting = !ready && Instant::now() < warmup;
            let deadline = self.pending.values().next().map(|p| p.deadline);
            tokio::select! {
                _ = &mut stopped => break,
                call = queue.recv(), if !waiting => {
                    let Some((query,reply)) = call else { break };
                    if !ready {
                        let _ = reply.send(Err(anyhow::anyhow!("workspace still indexing, retry shortly")));
                        continue;
                    }
                    self.dispatch(next,query,reply).await?;
                    next += 1;
                }
                msg = self.messages.recv() => self.receive(msg.context("server exited")??).await?,
                _ = sleep_until(warmup), if waiting => (),
                _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    let id = *self.pending.keys().next().unwrap();
                    self.send(json!({"method":"$/cancelRequest","params":{"id":id}})).await?;
                    self.finish(id, Err(anyhow::anyhow!("language server request timed out"))).await?;
                }
            }
        }
        self.send(json!({"id":next,"method":"shutdown","params":null}))
            .await?;
        timeout(Duration::from_secs(2), async {
            while let Some(msg) = self.messages.recv().await {
                let msg = msg?;
                if msg["id"] == next && msg.get("method").is_none() {
                    break;
                }
                self.server_request(&msg).await?;
            }
            self.send(json!({"method":"exit"})).await
        })
        .await??;
        Ok(())
    }
}

async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let mut length = None;
    let mut headers = reader.take(8192);
    loop {
        let mut line = String::new();
        if headers.read_line(&mut line).await? == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof))
                .context("language server closed stdout or sent oversized headers");
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, n)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(n.trim().parse::<usize>()?);
        }
    }
    let n = length.context("missing Content-Length")?;
    ensure!(n <= 16 * 1024 * 1024, "LSP frame exceeds 16 MiB");
    let mut body = vec![0; n];
    reader.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_use_byte_lengths_and_leave_the_next_message_intact() {
        let mut input = "Content-Type: application/json\r\ncontent-length: 6\r\n\r\n\"🦀\"Content-Length: 2\n\n{}".as_bytes();
        assert_eq!(read_frame(&mut input).await.unwrap(), "🦀");
        assert_eq!(read_frame(&mut input).await.unwrap(), json!({}));
        assert!(input.is_empty());
    }

    #[tokio::test]
    async fn rejects_invalid_lengths_and_incomplete_frames() {
        for frame in [
            "\r\n{}",
            "Content-Length: -1\r\n\r\n{}",
            "Content-Length: 3\r\n\r\n{}",
            "Content-Length: 2\r\n\r\n{]",
        ] {
            assert!(
                read_frame(&mut frame.as_bytes()).await.is_err(),
                "{frame:?}"
            );
        }
        let mut oversized = b"Content-Length: 16777217\r\n\r\n".as_slice();
        let error = read_frame(&mut oversized).await.unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }
}
