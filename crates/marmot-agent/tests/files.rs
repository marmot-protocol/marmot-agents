//! An agent sends a file to the chat (D-090), end to end through MDK: a person and the agent on
//! MDK's test relay, with a stand-in Blossom server for the encrypted file, and a stand-in harness
//! that asks the core to send the file each prompt names. What the person sees is read back from
//! the person's own storage, and the file is downloaded and decrypted as the person's app would.

mod common;

use common::{Chat, World, eventually};
use marmot_agent::carrier::Asked;
use marmot_agent::carrier::ITEM_KIND;
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, Emitted, FilesIn, Harness, MidTurn, Output, Prompt,
    Refusal, SendFile, Sessions,
};
use marmot_agent_events::body::{Body, Message, NoticeKind, StartedBy, Turn};
use marmot_agent_events::{AgentEvent, Header, State};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// A harness that, for each prompt, starts a turn and asks to send the file whose path is the
/// prompt's text; once the core says how it went, it says "sent" or "refused" and ends the turn.
struct Sender {
    out: mpsc::UnboundedReceiver<Output>,
    to_self: mpsc::UnboundedSender<Output>,
    /// The prompt each file request came from.
    asked: HashMap<String, Prompt>,
    /// How each file went, in order.
    results: Arc<Mutex<Vec<Result<(), Refusal>>>>,
    /// How many controls, such as an interrupt, reached it.
    controls: Arc<Mutex<u32>>,
    count: u64,
    seq: u64,
}

impl Sender {
    fn new(results: Arc<Mutex<Vec<Result<(), Refusal>>>>, controls: Arc<Mutex<u32>>) -> Self {
        let (to_self, out) = mpsc::unbounded_channel();
        Self {
            out,
            to_self,
            asked: HashMap::new(),
            results,
            controls,
            count: 0,
            seq: 0,
        }
    }

    fn emit(&mut self, prompt: &Prompt, n: u64, item: &str, state: State, body: Body, text: &str) {
        self.seq += 1;
        let header = Header {
            harness: "sender".into(),
            session: Some("s1".into()),
            turn: Some(format!("t{n}").into()),
            subagent: None,
            item: format!("{item}{n}").into(),
            seq: self.seq,
            state,
            title: item.into(),
            text: text.into(),
        };
        let prompts = match body {
            Body::Turn(_) => vec![prompt.message.clone()],
            _ => Vec::new(),
        };
        let _ = self.to_self.send(Output::Event(Emitted {
            event: AgentEvent::new(header, body, None).unwrap(),
            chat: Some(prompt.chat.id.clone()),
            prompts,
            settles: Vec::new(),
        }));
    }
}

fn turn() -> Body {
    Body::Turn(Turn {
        started_by: StartedBy::User,
        duration_ms: None,
        usage: None,
    })
}

impl Driver for Sender {
    fn harness(&self) -> Harness {
        Harness {
            name: "sender".into(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: true,
            mid_turn: MidTurn::Queue,
            sessions: Sessions::Core,
            resume: false,
            approvals: false,
            files_in: FilesIn::None,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        self.count += 1;
        let n = self.count;
        self.emit(&prompt, n, "turn", State::Running, turn(), "Working");
        let id = format!("call-{n}");
        self.asked.insert(id.clone(), prompt.clone());
        let _ = self.to_self.send(Output::SendFile(SendFile {
            id,
            chat: prompt.chat.id.clone(),
            path: prompt.text.clone().into(),
        }));
        Ok(())
    }

    async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
        Ok(())
    }

    async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
        *self.controls.lock().unwrap() += 1;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<Output> {
        self.out.recv().await
    }

    async fn file_sent(&mut self, id: String, result: Result<(), Refusal>) {
        let prompt = self
            .asked
            .remove(&id)
            .expect("a file this harness asked for");
        let n: u64 = id.trim_start_matches("call-").parse().unwrap();
        let said = if result.is_ok() { "sent" } else { "refused" };
        self.results.lock().unwrap().push(result);
        let words = format!("{said} {n}");
        let message = Body::Message(Message::default());
        self.emit(&prompt, n, "words", State::Done, message, &words);
        self.emit(&prompt, n, "turn", State::Done, turn(), "Done");
    }
}

// The agent sends a file from its working folder: the person receives it as an ordinary chat
// message carrying an encrypted attachment, tagged with the turn, and can download and read it.
// A file outside the folder, and a link in the folder that leads out of it, are refused: the
// person sees a refused notice that names no path, and the harness hears why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_sends_a_file_from_its_folder_and_nothing_from_outside() {
    let work = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("notes.txt"), "hello from the agent\n").unwrap();
    std::fs::write(outside.path().join("secret.txt"), "not for the chat\n").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        work.path().join("shortcut.txt"),
    )
    .unwrap();
    let settings = format!("[codex]\ncwd = \"{}\"\n", work.path().display());
    let world = World::new(&settings).await;
    world.runtime.start().await.unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let core = world.start(Sender::new(results.clone(), Arc::default()));
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group_hex = world.joined(&group).await;

    let ask = async |path: std::path::PathBuf| world.say(&group, &path.display().to_string()).await;
    ask(work.path().join("notes.txt")).await;
    world.words(&group_hex, "sent 1").await;
    ask(outside.path().join("secret.txt")).await;
    world.words(&group_hex, "refused 2").await;
    ask(work.path().join("shortcut.txt")).await;
    world.words(&group_hex, "refused 3").await;

    // The file: one chat message from the agent with an attachment, tagged with its turn, that the
    // person can download and read.
    let files = common::files_sent(&world, &group, 1).await;
    assert_eq!(files.len(), 1, "only the file in the folder was sent");
    let (name, bytes, turn) = &files[0];
    assert_eq!(name, "notes.txt");
    assert_eq!(bytes, b"hello from the agent\n");
    assert_eq!(
        turn.as_deref(),
        Some("t1"),
        "tagged with the turn it was sent in"
    );
    let message = world
        .sent_by_agent(&group_hex, 9)
        .into_iter()
        .find(|m| m.tags.iter().any(|t| t[0] == "imeta"))
        .unwrap();
    let imeta = message.tags.iter().find(|t| t[0] == "imeta").unwrap();
    let reference =
        marmot_app::media_attachment_from_imeta_tag(imeta, message.source_epoch, true).unwrap();
    assert_eq!(reference.media_type, "text/plain");

    // The refusals: the harness heard why, and the person saw it, without a path.
    let results = results.lock().unwrap().clone();
    assert!(results[0].is_ok());
    for refused in &results[1..] {
        let refusal = refused.as_ref().unwrap_err();
        assert_eq!(refusal.reason, marmot_agent_driver::Reason::NotAllowed);
    }
    let notices = eventually(|| {
        let notices: Vec<_> = world
            .items(&group_hex)
            .into_iter()
            .map(|(_, read)| read.item.event)
            .filter(|e| matches!(e.body(), Body::Notice(n) if n.kind == NoticeKind::Refused))
            .collect();
        (notices.len() == 2).then_some(notices)
    })
    .await;
    let private = [
        outside.path().display().to_string(),
        work.path().display().to_string(),
        "secret".into(),
        "shortcut".into(),
    ];
    for notice in &notices {
        let Body::Notice(body) = notice.body() else {
            unreachable!()
        };
        assert_eq!(body.reason.as_deref(), Some("not_allowed"));
        let shown = serde_json::to_string(notice).unwrap();
        for value in &private {
            assert!(!shown.contains(value.as_str()), "a notice names {value}");
        }
    }
    let everything: Vec<String> = world
        .sent_by_agent(&group_hex, 9)
        .into_iter()
        .chain(world.sent_by_agent(&group_hex, ITEM_KIND))
        .map(|m| format!("{} {:?}", m.plaintext, m.tags))
        .collect();
    assert!(
        everything.iter().all(|m| !m.contains("not for the chat")),
        "nothing from outside reached the chat"
    );

    core.stop().await;
    world.runtime.shutdown().await;
}

// A file that is slow to upload holds up nothing else: while it uploads, the person's interrupt
// still reaches the harness, and the file's outcome reaches the harness once, when it is done.
// The stand-in Blossom server holds the file until the interrupt has reached the harness, so the
// upload cannot end first on a slow machine: the interrupt would then come after the turn ended,
// and be refused as having nothing to stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_upload_holds_up_nothing_else() {
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("notes.txt"), "hello from the agent\n").unwrap();
    let settings = format!("[codex]\ncwd = \"{}\"\n", work.path().display());
    let (world, uploads) = World::with_held_files(&settings).await;
    world.runtime.start().await.unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let controls = Arc::new(Mutex::new(0));
    let core = world.start(Sender::new(results.clone(), controls.clone()));
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let hex = world.joined(&group).await;
    uploads.hold();
    let chat = Chat {
        world: &world,
        group: group.clone(),
        hex: hex.clone(),
        turn: common::TURN,
    };

    let path = work.path().join("notes.txt").display().to_string();
    chat.say(&path).await;
    // The interrupt names the chat's running turn, so wait until the person sees it running: sent
    // before the core has the turn, it is refused as having nothing to stop.
    eventually(|| {
        chat.latest().into_iter().find(|(_, read)| {
            matches!(read.item.event.body(), Body::Turn(_))
                && read.item.event.header().state == State::Running
        })
    })
    .await;
    eventually(|| (uploads.started() == 1).then_some(())).await;
    chat.ask(None, &Asked::Interrupt, "Stop").await;
    eventually(|| (*controls.lock().unwrap() == 1).then_some(())).await;
    assert!(
        results.lock().unwrap().is_empty(),
        "the interrupt arrived while the file was still uploading"
    );
    uploads.release();
    world.words(&hex, "sent 1").await;
    assert_eq!(results.lock().unwrap().len(), 1, "one outcome for the file");
    assert_eq!(common::files_sent(&world, &group, 1).await.len(), 1);

    core.stop().await;
    world.runtime.shutdown().await;
}

#[derive(Clone)]
struct ReceivedFile {
    name: String,
    media_type: String,
    bytes: Vec<u8>,
    path: std::path::PathBuf,
}

#[derive(Clone)]
struct ReceivedPrompt {
    text: String,
    reply_to: Option<String>,
    files: Vec<ReceivedFile>,
}

/// A driver that accepts any inbound file (`FilesIn::Any`) and records each prompt's text and
/// staged attachment bytes.
struct Receiver {
    received: Arc<Mutex<Vec<ReceivedPrompt>>>,
}

impl Driver for Receiver {
    fn harness(&self) -> Harness {
        Harness {
            name: "receiver".into(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: false,
            mid_turn: MidTurn::Queue,
            sessions: Sessions::Own,
            resume: true,
            approvals: false,
            files_in: FilesIn::Any,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        let mut files = Vec::new();
        for att in prompt.attachments {
            let bytes = std::fs::read(&att.path).expect("staged attachment is readable");
            files.push(ReceivedFile {
                name: att.name,
                media_type: att.media_type,
                bytes,
                path: att.path,
            });
        }
        self.received.lock().unwrap().push(ReceivedPrompt {
            text: prompt.text,
            reply_to: prompt.reply_to.map(|q| q.text),
            files,
        });
        Ok(())
    }

    async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
        Ok(())
    }

    async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
        Ok(())
    }

    async fn next_event(&mut self) -> Option<Output> {
        std::future::pending().await
    }
}

// Inbound attachments: an authorized captioned image sent over Marmot is downloaded, decrypted,
// staged outside the account home, and delivered to a FilesIn::Any driver with the original bytes
// and caption; a broken attachment sends a clear notice rather than an empty prompt (#287).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_captioned_image_reaches_driver_and_failed_attachment_notifies_sender() {
    let world = World::new("[connector]\n").await;
    world.runtime.start().await.unwrap();

    let received = Arc::new(Mutex::new(Vec::new()));
    let driver = Receiver {
        received: received.clone(),
    };
    let core = world.start(driver);
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group_hex = world.joined(&group).await;

    // Minimal valid 1x1 RGB PNG (IHDR + IDAT + IEND); MDK validates PNG chunks on upload.
    let png_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let request = marmot_app::MediaUploadRequest {
        attachments: vec![marmot_app::MediaUploadAttachmentRequest {
            file_name: "screenshot.png".into(),
            media_type: "image/png".into(),
            plaintext: png_bytes.clone(),
            dim: None,
            thumbhash: None,
        }],
        caption: Some("What is in this screenshot?".into()),
        send: true,
        blossom_server: None,
        message_tags: Vec::new(),
    };
    world
        .runtime
        .upload_media(&world.person, &group, request)
        .await
        .unwrap();

    let delivered = eventually(|| {
        let got = received.lock().unwrap();
        (!got.is_empty()).then(|| got[0].clone())
    })
    .await;
    assert_eq!(delivered.text, "What is in this screenshot?");
    assert_eq!(delivered.files.len(), 1);
    let got = &delivered.files[0];
    assert_eq!(got.name, "screenshot.png");
    assert_eq!(got.media_type, "image/png");
    assert_eq!(got.bytes, png_bytes);
    let staged_path = &got.path;
    assert!(
        !staged_path.starts_with(&world.config.home),
        "staged attachment must never live inside the account home"
    );

    // An uncaptioned attachment whose Blossom blob returns 404 notifies the sender and sends no
    // empty prompt.
    let dead_blossom = {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serve_base = base.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let serve_base = serve_base.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let end = loop {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    while req.len() < end + len {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let body = &req[end..end + len];
                    let method = head.split_whitespace().next().unwrap_or("");
                    let (status, ctype, reply) = if method == "PUT" {
                        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(body));
                        let desc = serde_json::json!({
                            "url": format!("{serve_base}/{hash}.bin"),
                            "sha256": hash,
                            "size": body.len(),
                            "type": "application/octet-stream",
                            "uploaded": 1,
                        });
                        (201, "application/json", desc.to_string().into_bytes())
                    } else {
                        (404, "text/plain", b"not found".to_vec())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&reply).await;
                });
            }
        });
        base
    };
    world
        .runtime
        .upload_media(
            &world.person,
            &group,
            marmot_app::MediaUploadRequest {
                attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                    file_name: "missing.png".into(),
                    media_type: "image/png".into(),
                    plaintext: b"gone".to_vec(),
                    dim: None,
                    thumbhash: None,
                }],
                caption: None,
                send: true,
                blossom_server: Some(dead_blossom),
                message_tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    let notice = eventually(|| {
        world
            .items(&group_hex)
            .into_iter()
            .map(|(_, read)| read.item.event)
            .find(|e| matches!(e.body(), Body::Notice(n) if n.kind == NoticeKind::Refused && n.reason.as_deref() == Some("failed")))
    })
    .await;
    let shown = serde_json::to_string(&notice).unwrap();
    assert!(
        !shown.contains(staged_path.to_str().unwrap()),
        "failure notice must not leak local paths"
    );
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "broken uncaptioned attachment must not deliver an empty prompt"
    );

    core.stop().await;
    assert!(
        !staged_path.exists(),
        "staged inbound files must be cleaned up when the core stops"
    );
    world.runtime.shutdown().await;
}

// A slow inbound attachment download runs in the background so another chat's prompt still
// reaches the driver immediately without waiting for the stalled download (#287).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_inbound_download_does_not_stall_other_chats() {
    let world = World::new("[connector]\n").await;
    world.runtime.start().await.unwrap();

    // Stand-in Blossom server that accepts PUT immediately and holds GET while the gate is closed.
    let (allow_gets_tx, allow_gets_rx) = tokio::sync::watch::channel(false);
    let (get_started_tx, mut get_started_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let slow_blossom = {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serve_base = base.clone();
        let blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let serve_base = serve_base.clone();
                let blobs = blobs.clone();
                let mut allow_gets_rx = allow_gets_rx.clone();
                let get_started_tx = get_started_tx.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let end = loop {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    while req.len() < end + len {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let body = req[end..end + len].to_vec();
                    let mut words = head.split_whitespace();
                    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
                    let (status, ctype, reply) = match method {
                        "PUT" => {
                            let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&body));
                            let desc = serde_json::json!({
                                "url": format!("{serve_base}/{hash}.bin"),
                                "sha256": hash,
                                "size": body.len(),
                                "type": "application/octet-stream",
                                "uploaded": 1,
                            });
                            blobs.lock().unwrap().insert(hash, body);
                            (201, "application/json", desc.to_string().into_bytes())
                        }
                        "GET" => {
                            let _ = get_started_tx.send(path.to_string());
                            let _ = allow_gets_rx.wait_for(|&open| open).await;
                            let hash = path.trim_start_matches('/').split('.').next().unwrap_or("");
                            match blobs.lock().unwrap().get(hash) {
                                Some(b) => (200, "application/octet-stream", b.clone()),
                                None => (404, "text/plain", b"not found".to_vec()),
                            }
                        }
                        _ => (404, "text/plain", b"not found".to_vec()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&reply).await;
                });
            }
        });
        base
    };

    let received = Arc::new(Mutex::new(Vec::new()));
    let core = world.start(Receiver {
        received: received.clone(),
    });
    let chat_a = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    world.joined(&chat_a).await;
    let chat_b = world
        .runtime
        .create_group(
            &world.person,
            "Second",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .unwrap();
    world.joined(&chat_b).await;

    // Start a stalled download in chat_a.
    world
        .runtime
        .upload_media(
            &world.person,
            &chat_a,
            marmot_app::MediaUploadRequest {
                attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                    file_name: "slow.png".into(),
                    media_type: "image/png".into(),
                    plaintext: b"slow-bytes".to_vec(),
                    dim: None,
                    thumbhash: None,
                }],
                caption: Some("slow image".into()),
                send: true,
                blossom_server: Some(slow_blossom.clone()),
                message_tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    let slow_path = tokio::time::timeout(std::time::Duration::from_secs(15), get_started_rx.recv())
        .await
        .expect("download started")
        .expect("server still running");

    // While chat_a's download is stalled, a mentioned prompt in chat_b still arrives immediately.
    let agent_npub = marmot_app::npub_for_account_id(&world.agent).unwrap();
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &chat_b,
            format!("@{agent_npub} urgent ping"),
            vec![vec!["p".into(), world.agent.clone()]],
            "urgent-ping".into(),
        )
        .await
        .unwrap();
    eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.text == "urgent ping")
            .then_some(())
    })
    .await;

    // Now open the Blossom gate and verify chat_a's download arrives with its bytes intact.
    allow_gets_tx.send_replace(true);
    eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .any(|p| {
                p.text == "slow image" && p.files.len() == 1 && p.files[0].bytes == b"slow-bytes"
            })
            .then_some(())
    })
    .await;

    core.stop().await;

    // Close the gate again so the next upload stalls under core2. Stopping the core while a
    // download is stalled leaves the group's read mark before that message so the next core
    // delivers it once started (D-180, D-197).
    allow_gets_tx.send_replace(false);
    let received_after = Arc::new(Mutex::new(Vec::new()));
    let core2 = world.start(Receiver {
        received: received_after.clone(),
    });
    world
        .runtime
        .upload_media(
            &world.person,
            &chat_a,
            marmot_app::MediaUploadRequest {
                attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                    file_name: "after-restart.png".into(),
                    media_type: "image/png".into(),
                    plaintext: b"survives-stop".to_vec(),
                    dim: None,
                    thumbhash: None,
                }],
                caption: Some("survives stop".into()),
                send: true,
                blossom_server: Some(slow_blossom),
                message_tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while let Some(path) = get_started_rx.recv().await {
            if path != slow_path {
                return Some(path);
            }
        }
        None
    })
    .await
    .expect("second download started")
    .expect("server still running");
    core2.stop().await;
    assert!(
        received_after.lock().unwrap().is_empty(),
        "stalled download was aborted on stop without delivering"
    );

    // Start core3 and open the Blossom gate: the unread message is delivered cleanly.
    let received_third = Arc::new(Mutex::new(Vec::new()));
    let core3 = world.start(Receiver {
        received: received_third.clone(),
    });
    allow_gets_tx.send_replace(true);
    eventually(|| {
        received_third
            .lock()
            .unwrap()
            .iter()
            .any(|p| {
                p.text == "survives stop"
                    && p.files.len() == 1
                    && p.files[0].bytes == b"survives-stop"
            })
            .then_some(())
    })
    .await;

    core3.stop().await;
    world.runtime.shutdown().await;
}

// Contract (D-185, D-188, D-197, #575): replying to an active message carrying attachments while
// addressing the agent forwards the quoted attachments through the normal download/staging path
// (direct attachments on the reply come first). Unaddressed replies trigger no downloads, and a
// reply to a deleted attachment message never downloads or leaks the deleted file's metadata.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quoted_attachments_are_forwarded_only_for_active_addressed_replies() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let world = World::new("[connector]\n").await;
    world.runtime.start().await.unwrap();

    let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let blossom = {
        let gets = gets.clone();
        let blobs = blobs.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serve_base = base.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let gets = gets.clone();
                let blobs = blobs.clone();
                let serve_base = serve_base.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let end = loop {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while req.len() < end + len {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let body = req[end..end + len].to_vec();
                    let line = head.lines().next().unwrap_or("");
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("/");
                    let (status, ctype, reply) = match (method, path) {
                        ("PUT", "/upload") => {
                            let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&body));
                            blobs.lock().unwrap().insert(hash.clone(), body.clone());
                            let url = format!("{serve_base}/{hash}");
                            let json = format!(
                                r#"{{"url":"{url}","sha256":"{hash}","size":{},"type":"application/octet-stream","uploaded":1}}"#,
                                body.len()
                            );
                            (200, "application/json", json.into_bytes())
                        }
                        ("GET", p) => {
                            gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            let hash = p.trim_start_matches('/');
                            match blobs.lock().unwrap().get(hash) {
                                Some(b) => (200, "application/octet-stream", b.clone()),
                                None => (404, "text/plain", b"not found".to_vec()),
                            }
                        }
                        _ => (404, "text/plain", b"not found".to_vec()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&reply).await;
                });
            }
        });
        base
    };

    let received = Arc::new(Mutex::new(Vec::new()));
    let core = world.start(Receiver {
        received: received.clone(),
    });
    let group = world
        .runtime
        .create_group(
            &world.person,
            "Docs",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .unwrap();
    let group_hex = world.joined(&group).await;
    let agent_npub = marmot_app::npub_for_account_id(&world.agent).unwrap();

    // 1. Unaddressed file message in the group: must NOT trigger a download.
    let original = world
        .runtime
        .upload_media(
            &world.person,
            &group,
            marmot_app::MediaUploadRequest {
                attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                    file_name: "notes.txt".into(),
                    media_type: "text/plain".into(),
                    plaintext: b"quoted-secret".to_vec(),
                    dim: None,
                    thumbhash: None,
                }],
                caption: Some("draft notes".into()),
                send: true,
                blossom_server: Some(blossom.clone()),
                message_tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .sent
        .expect("original uploaded");
    let orig_id = original.message_ids[0].clone();

    // 2. Unaddressed reply to that file message: must NOT trigger a download either.
    let unaddressed_reply = world
        .runtime
        .reply_to_message(&world.person, &group, &orig_id, "fyi everyone")
        .await
        .unwrap();
    let unaddressed_reply_id = unaddressed_reply.message_ids[0].clone();
    // Wait until the agent's MDK storage has stored both unaddressed messages before sending the
    // sentinel so the zero-GET assertion cannot race ahead of their arrival.
    eventually(|| {
        let has_orig = world
            .runtime
            .message_by_id(&world.marmot.label, &group_hex, &orig_id)
            .unwrap()
            .is_some();
        let has_reply = world
            .runtime
            .message_by_id(&world.marmot.label, &group_hex, &unaddressed_reply_id)
            .unwrap()
            .is_some();
        (has_orig && has_reply).then_some(())
    })
    .await;
    // Sentinel addressed message so we know the core processed both unaddressed messages above.
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &group,
            format!("@{agent_npub} ping-before"),
            vec![vec!["p".into(), world.agent.clone()]],
            "ping-before".into(),
        )
        .await
        .unwrap();
    eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.text == "ping-before")
            .then_some(())
    })
    .await;
    assert_eq!(
        gets.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "unaddressed attachment and unaddressed reply must not download"
    );

    // 2b. Slash-command reply to an active file message: keeps exact command text (D-031) and
    //     must NOT download or attach the quoted file.
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &group,
            format!("@{agent_npub} /compact"),
            vec![
                vec!["e".into(), orig_id.clone()],
                vec!["p".into(), world.agent.clone()],
            ],
            "reply-slash".into(),
        )
        .await
        .unwrap();
    let slash_prompt = eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.text == "/compact")
            .cloned()
    })
    .await;
    assert!(slash_prompt.files.is_empty());
    assert_eq!(
        gets.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "slash-command reply must not download quoted attachments"
    );

    // 3. Addressed reply to the active file message: downloads and delivers the quoted file.
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &group,
            format!("@{agent_npub} summarize this"),
            vec![
                vec!["e".into(), orig_id.clone()],
                vec!["p".into(), world.agent.clone()],
            ],
            "reply-addressed".into(),
        )
        .await
        .unwrap();
    let reply_prompt = eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.text == "summarize this")
            .cloned()
    })
    .await;
    assert_eq!(reply_prompt.files.len(), 1);
    assert_eq!(reply_prompt.files[0].name, "notes.txt");
    assert_eq!(reply_prompt.files[0].media_type, "text/plain");
    assert_eq!(reply_prompt.files[0].bytes, b"quoted-secret");
    assert_eq!(
        reply_prompt.reply_to.as_deref(),
        Some("draft notes\n[file: notes.txt (text/plain)]")
    );

    // 4. Addressed reply carrying its own attachment AND quoting the original file message:
    //    both files arrive, direct attachment first, quoted attachment second.
    world
        .runtime
        .upload_media(
            &world.person,
            &group,
            marmot_app::MediaUploadRequest {
                attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                    file_name: "diff.txt".into(),
                    media_type: "text/plain".into(),
                    plaintext: b"direct-diff".to_vec(),
                    dim: None,
                    thumbhash: None,
                }],
                caption: Some(format!("@{agent_npub} compare these")),
                send: true,
                blossom_server: Some(blossom.clone()),
                message_tags: vec![
                    vec!["e".into(), orig_id.clone()],
                    vec!["p".into(), world.agent.clone()],
                ],
            },
        )
        .await
        .unwrap();
    let both_prompt = eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.text == "compare these")
            .cloned()
    })
    .await;
    assert_eq!(both_prompt.files.len(), 2);
    assert_eq!(both_prompt.files[0].name, "diff.txt");
    assert_eq!(both_prompt.files[0].bytes, b"direct-diff");
    assert_eq!(both_prompt.files[1].name, "notes.txt");
    assert_eq!(both_prompt.files[1].bytes, b"quoted-secret");

    // 5. Deleting the original message prevents any future reply from downloading or leaking it.
    let gets_before_delete = gets.load(std::sync::atomic::Ordering::SeqCst);
    world
        .runtime
        .delete_message(&world.person, &group, &orig_id)
        .await
        .unwrap();
    eventually(|| {
        world
            .runtime
            .message_target(&world.marmot.label, &group_hex, &orig_id)
            .unwrap()
            .filter(|m| m.deleted)
    })
    .await;
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &group,
            format!("@{agent_npub} after delete"),
            vec![
                vec!["e".into(), orig_id.clone()],
                vec!["p".into(), world.agent.clone()],
            ],
            "reply-deleted".into(),
        )
        .await
        .unwrap();
    let deleted_prompt = eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.text == "after delete")
            .cloned()
    })
    .await;
    assert!(deleted_prompt.files.is_empty());
    assert_eq!(
        deleted_prompt.reply_to.as_deref(),
        Some("[this message was deleted]")
    );
    assert!(
        !deleted_prompt.text.contains("notes.txt"),
        "deleted filename must never leak into prompt text"
    );
    assert_eq!(
        gets.load(std::sync::atomic::Ordering::SeqCst),
        gets_before_delete,
        "deleted quoted message must not trigger a download"
    );

    core.stop().await;
    world.runtime.shutdown().await;
}

// Contract (D-188, D-197, D-234): replying to a file the agent itself sent (addressed implicitly
// because the quoted author is the agent) downloads and delivers that file cleanly with no failure
// notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reply_to_agent_sent_file_forwards_quoted_attachment() {
    struct SendThenReceive {
        out: mpsc::UnboundedReceiver<Output>,
        to_self: mpsc::UnboundedSender<Output>,
        send_path: std::path::PathBuf,
        sent_once: bool,
        received: Arc<Mutex<Vec<ReceivedPrompt>>>,
    }

    impl Driver for SendThenReceive {
        fn harness(&self) -> Harness {
            Harness {
                name: "send-recv".into(),
                version: None,
            }
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities {
                interrupt: false,
                mid_turn: MidTurn::Queue,
                sessions: Sessions::Own,
                resume: true,
                approvals: false,
                files_in: FilesIn::Any,
                subagents: false,
                stop_subagent: false,
                approval_commands: Vec::new(),
            }
        }

        async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
            let mut files = Vec::new();
            for att in prompt.attachments {
                let bytes = std::fs::read(&att.path).expect("staged attachment is readable");
                files.push(ReceivedFile {
                    name: att.name,
                    media_type: att.media_type,
                    bytes,
                    path: att.path,
                });
            }
            if !self.sent_once {
                self.sent_once = true;
                let _ = self.to_self.send(Output::SendFile(SendFile {
                    id: "send-1".into(),
                    chat: prompt.chat.id.clone(),
                    path: self.send_path.clone(),
                }));
            }
            self.received.lock().unwrap().push(ReceivedPrompt {
                text: prompt.text,
                reply_to: prompt.reply_to.map(|q| q.text),
                files,
            });
            Ok(())
        }

        async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
            Ok(())
        }

        async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
            Ok(())
        }

        async fn next_event(&mut self) -> Option<Output> {
            self.out.recv().await
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let outbound = dir.path().join("outbound.txt");
    std::fs::write(&outbound, b"agent-made-file").unwrap();
    let extra = format!("files_from = [\"{}\"]\n[connector]\n", dir.path().display());
    let world = World::new(&extra).await;
    world.runtime.start().await.unwrap();

    let (to_self, out) = mpsc::unbounded_channel();
    let received = Arc::new(Mutex::new(Vec::new()));
    let core = world.start(SendThenReceive {
        out,
        to_self,
        send_path: outbound,
        sent_once: false,
        received: received.clone(),
    });
    let group = world
        .runtime
        .create_group(
            &world.person,
            "AgentFile",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .unwrap();
    let group_hex = world.joined(&group).await;
    let agent_npub = marmot_app::npub_for_account_id(&world.agent).unwrap();

    // Ask the agent to send `outbound.txt`.
    world
        .runtime
        .submit_tagged_text(
            &world.person,
            &group,
            format!("@{agent_npub} generate report"),
            vec![vec!["p".into(), world.agent.clone()]],
            "ask-send".into(),
        )
        .await
        .unwrap();
    let agent_file_msg = eventually(|| {
        let mut sent = world.sent_by_agent(&group_hex, 9);
        sent.retain(|m| m.tags.iter().any(|t| t[0] == "imeta"));
        sent.into_iter().next()
    })
    .await;

    // Reply directly to the agent's file message (no explicit @mention needed).
    world
        .runtime
        .reply_to_message(
            &world.person,
            &group,
            &agent_file_msg.message_id_hex,
            "revise section 2",
        )
        .await
        .unwrap();
    let reply_prompt = eventually(|| {
        received
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.text == "revise section 2")
            .cloned()
    })
    .await;
    assert_eq!(reply_prompt.files.len(), 1);
    assert_eq!(reply_prompt.files[0].name, "outbound.txt");
    assert_eq!(reply_prompt.files[0].bytes, b"agent-made-file");

    // Verify no failed attachment notice was sent.
    let failed_notices: Vec<_> = world
        .items(&group_hex)
        .into_iter()
        .map(|(_, read)| read.item.event)
        .filter(|e| {
            matches!(
                e.body(),
                Body::Notice(n) if n.kind == NoticeKind::Refused && n.reason.as_deref() == Some("failed")
            )
        })
        .collect();
    assert!(
        failed_notices.is_empty(),
        "reply to agent's own file must not produce a failed-download notice"
    );

    core.stop().await;
    world.runtime.shutdown().await;
}

// Contract (D-197, #575): covers existing sequential serialization of a multi-message attachment
// burst via `busy_groups`. While the first attachment download is held, two more addressed
// attachment messages arrive and are stored; `busy_groups` prevents overlapping per-group
// downloads, and once released every file is delivered once in the agent's storage order with
// zero drops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_message_attachment_burst_delivers_all_files_in_order() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let world = World::new("[connector]\n").await;
    world.runtime.start().await.unwrap();

    let (allow_gets_tx, allow_gets_rx) = tokio::sync::watch::channel(false);
    let (get_started_tx, mut get_started_rx) = mpsc::unbounded_channel::<String>();
    let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let gated_blossom = {
        let gets = gets.clone();
        let blobs = blobs.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serve_base = base.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut rx = allow_gets_rx.clone();
                let started = get_started_tx.clone();
                let gets = gets.clone();
                let blobs = blobs.clone();
                let serve_base = serve_base.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let end = loop {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..end]).to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while req.len() < end + len {
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let body = req[end..end + len].to_vec();
                    let line = head.lines().next().unwrap_or("");
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("/");
                    let (status, ctype, reply) = match (method, path) {
                        ("PUT", "/upload") => {
                            let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&body));
                            blobs.lock().unwrap().insert(hash.clone(), body.clone());
                            let url = format!("{serve_base}/{hash}");
                            let json = format!(
                                r#"{{"url":"{url}","sha256":"{hash}","size":{},"type":"application/octet-stream","uploaded":1}}"#,
                                body.len()
                            );
                            (200, "application/json", json.into_bytes())
                        }
                        ("GET", p) => {
                            gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            let _ = started.send(p.to_string());
                            let _ = rx.wait_for(|&ok| ok).await;
                            let hash = p.trim_start_matches('/');
                            match blobs.lock().unwrap().get(hash) {
                                Some(b) => (200, "application/octet-stream", b.clone()),
                                None => (404, "text/plain", b"not found".to_vec()),
                            }
                        }
                        _ => (404, "text/plain", b"not found".to_vec()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&reply).await;
                });
            }
        });
        base
    };

    let received = Arc::new(Mutex::new(Vec::new()));
    let core = world.start(Receiver {
        received: received.clone(),
    });
    let group = world
        .runtime
        .create_group(
            &world.person,
            "Burst",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .unwrap();
    let group_hex = world.joined(&group).await;
    let agent_npub = marmot_app::npub_for_account_id(&world.agent).unwrap();

    let items = [
        ("batch item 1", "doc1.txt", b"first-doc".as_slice()),
        ("batch item 2", "doc2.txt", b"second-doc".as_slice()),
        ("batch item 3", "doc3.txt", b"third-doc".as_slice()),
    ];
    let mut sent_ids = Vec::new();
    for (i, (caption, name, body)) in items.iter().enumerate() {
        let sent = world
            .runtime
            .upload_media(
                &world.person,
                &group,
                marmot_app::MediaUploadRequest {
                    attachments: vec![marmot_app::MediaUploadAttachmentRequest {
                        file_name: (*name).into(),
                        media_type: "text/plain".into(),
                        plaintext: body.to_vec(),
                        dim: None,
                        thumbhash: None,
                    }],
                    caption: Some(format!("@{agent_npub} {caption}")),
                    send: true,
                    blossom_server: Some(gated_blossom.clone()),
                    message_tags: vec![vec!["p".into(), world.agent.clone()]],
                },
            )
            .await
            .unwrap()
            .sent
            .expect("burst item uploaded");
        sent_ids.push(sent.message_ids[0].clone());
        if i == 0 {
            // Wait until the first message's download is in flight and held.
            tokio::time::timeout(std::time::Duration::from_secs(15), get_started_rx.recv())
                .await
                .expect("first download started")
                .expect("server still running");
        }
    }

    // Wait until all three messages are stored on the agent's side while download 1 is still held.
    eventually(|| {
        sent_ids
            .iter()
            .all(|id| {
                world
                    .runtime
                    .message_by_id(&world.marmot.label, &group_hex, id)
                    .unwrap()
                    .is_some()
            })
            .then_some(())
    })
    .await;
    assert_eq!(
        gets.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "busy_groups must serialize per-group downloads while the first is in flight"
    );

    // Record the exact storage order on the agent's side before releasing the gate.
    let expected_order: Vec<&str> = world
        .marmot
        .stored(
            &marmot_agent::GroupKey::from(group_hex.as_str()),
            i64::MIN,
            100,
        )
        .unwrap()
        .messages
        .into_iter()
        .filter_map(|m| {
            sent_ids
                .iter()
                .position(|id| id == &m.event.0)
                .map(|idx| items[idx].0)
        })
        .collect();
    assert_eq!(expected_order.len(), 3);

    // Release the Blossom gate: all three prompts arrive once each in storage order.
    allow_gets_tx.send_replace(true);
    let got = eventually(|| {
        let got = received.lock().unwrap();
        (got.len() == 3).then(|| got.clone())
    })
    .await;
    let expected: Vec<(&str, &str, &[u8])> = expected_order
        .iter()
        .map(|caption| {
            *items
                .iter()
                .find(|(c, _, _)| c == caption)
                .expect("known item")
        })
        .collect();
    let summary: Vec<(&str, &str, &[u8])> = got
        .iter()
        .map(|p| {
            assert_eq!(p.files.len(), 1);
            (
                p.text.as_str(),
                p.files[0].name.as_str(),
                p.files[0].bytes.as_slice(),
            )
        })
        .collect();
    assert_eq!(summary, expected);

    core.stop().await;
    world.runtime.shutdown().await;
}
