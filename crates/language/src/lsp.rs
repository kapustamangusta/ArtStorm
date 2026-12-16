use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
    ops::Range,
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use editor_core::{Document, Selection, Snapshot};
use lsp_types::{Position, Range as LspRange, TextEdit};
use serde_json::{Value, json};
use url::Url;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Encoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl Encoding {
    pub fn position(self, document: &Document, byte: usize) -> Position {
        let line = document.line_at(byte);
        let start = document.line_start(line);
        let column = match self {
            Self::Utf8 => byte - start,
            Self::Utf16 => document.utf16_at(byte) - document.utf16_at(start),
            Self::Utf32 => document.slice(start..byte).chars().count(),
        };
        Position::new(line as u32, column as u32)
    }

    pub fn byte(self, document: &Document, position: Position) -> usize {
        let line = position.line as usize;
        if line >= document.line_count() {
            return document.len();
        }
        let start = document.line_start(line);
        let text = document.line(line);
        let column = position.character as usize;
        let mut units = 0;
        for (byte, ch) in text.char_indices() {
            units += match self {
                Self::Utf8 => ch.len_utf8(),
                Self::Utf16 => ch.len_utf16(),
                Self::Utf32 => 1,
            };
            if units > column {
                return start + byte;
            }
        }
        start + text.len()
    }

    pub fn range(self, document: &Document, range: LspRange) -> Range<usize> {
        let start = self.byte(document, range.start);
        start..self.byte(document, range.end).max(start)
    }
}

pub struct Diagnostic {
    pub range: LspRange,
    pub message: String,
    pub severity: u64,
}

pub struct Completion {
    pub label: String,
    pub text: String,
    pub range: Option<LspRange>,
    pub additional_edits: Vec<(LspRange, String)>,
}

pub struct Location {
    pub path: PathBuf,
    pub position: Position,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Definition,
    Completion,
    Formatting,
}

pub enum Event {
    Ready(Encoding),
    Failed(String),
    Diagnostics {
        uri: String,
        version: u64,
        items: Vec<Diagnostic>,
    },
    Definition {
        uri: String,
        version: u64,
        caret: usize,
        context: u64,
        target: Option<Location>,
    },
    Completion {
        uri: String,
        version: u64,
        caret: usize,
        context: u64,
        items: Vec<Completion>,
    },
    Formatting {
        uri: String,
        version: u64,
        edits: Vec<TextEdit>,
    },
    RequestError {
        uri: String,
        version: u64,
        caret: usize,
        context: u64,
        kind: Request,
        message: String,
    },
}

enum Message {
    Open(String, Snapshot),
    Change(String, Snapshot),
    Save(String),
    Close(String),
    Request(Query),
    Incoming(Value),
    ReadError(String),
    Stop,
}

struct Query {
    uri: String,
    version: u64,
    caret: usize,
    context: u64,
    position: Position,
    kind: Request,
}

pub struct Client {
    sender: Sender<Message>,
}

impl Client {
    pub fn start(root: PathBuf) -> (Self, async_channel::Receiver<Event>) {
        let (sender, messages) = mpsc::channel();
        let (events, receiver) = async_channel::unbounded();
        let incoming = sender.clone();
        thread::spawn(move || {
            if let Err(error) = run(root, messages, incoming, &events) {
                let _ = events.send_blocking(Event::Failed(format!("{error:#}")));
            }
        });
        (Self { sender }, receiver)
    }

    pub fn open(&self, uri: String, snapshot: Snapshot) {
        let _ = self.sender.send(Message::Open(uri, snapshot));
    }

    pub fn change(&self, uri: String, snapshot: Snapshot) {
        let _ = self.sender.send(Message::Change(uri, snapshot));
    }

    pub fn save(&self, uri: String) {
        let _ = self.sender.send(Message::Save(uri));
    }

    pub fn close(&self, uri: String) {
        let _ = self.sender.send(Message::Close(uri));
    }

    pub fn request(
        &self,
        uri: String,
        document: &Document,
        encoding: Encoding,
        kind: Request,
        context: u64,
    ) {
        let caret = document.selection().head;
        let _ = self.sender.send(Message::Request(Query {
            uri,
            version: document.version(),
            caret,
            context,
            position: encoding.position(document, caret),
            kind,
        }));
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Stop);
    }
}

pub fn file_uri(path: &Path) -> Option<String> {
    Url::from_file_path(path).ok().map(|url| url.to_string())
}

fn run(
    root: PathBuf,
    messages: Receiver<Message>,
    incoming: Sender<Message>,
    events: &async_channel::Sender<Event>,
) -> Result<()> {
    let root_uri = file_uri(&root).ok_or_else(|| anyhow!("Неверный путь рабочей папки"))?;
    let executable =
        std::env::var_os("ARTSTORM_RUST_ANALYZER").unwrap_or_else(|| "rust-analyzer".into());
    let mut command = Command::new(executable);
    command
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .context("Не удалось запустить rust-analyzer")?;
    let mut output = BufReader::new(child.stdout.take().unwrap());
    thread::spawn(move || {
        loop {
            let message = match read_message(&mut output) {
                Ok(value) => Message::Incoming(value),
                Err(error) => {
                    let _ = incoming.send(Message::ReadError(format!("rust-analyzer: {error:#}")));
                    break;
                }
            };
            if incoming.send(message).is_err() {
                break;
            }
        }
    });
    let mut input = child.stdin.take().unwrap();
    let name = root
        .file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy();
    let result = serve(&mut input, &messages, events, root_uri, &name);
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn serve(
    input: &mut ChildStdin,
    messages: &Receiver<Message>,
    events: &async_channel::Sender<Event>,
    root: String,
    name: &str,
) -> Result<()> {
    write_message(
        input,
        json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{
                "processId":std::process::id(),
                "clientInfo":{"name":"ArtStorm","version":env!("CARGO_PKG_VERSION")},
                "rootUri":root,
                "workspaceFolders":[{"uri":root,"name":name}],
                "capabilities":{
                    "general":{"positionEncodings":["utf-8","utf-16","utf-32"]},
                    "workspace":{"workspaceFolders":true,"configuration":true},
                    "textDocument":{
                        "completion":{"completionItem":{"snippetSupport":false}},
                        "publishDiagnostics":{"versionSupport":true},
                        "definition":{"linkSupport":true}
                    }
                }
            }
        }),
    )?;
    let mut opened = HashMap::<String, u64>::new();
    let mut pending = HashMap::<u64, Query>::new();
    let mut waiting = Vec::new();
    let mut next_id = 2;
    let mut ready = false;
    loop {
        let message = if ready {
            messages.recv().ok()
        } else {
            match messages.recv_timeout(Duration::from_secs(30)) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    bail!("rust-analyzer не ответил на initialize")
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        };
        let Some(message) = message else { break };
        match message {
            Message::Stop => {
                if ready {
                    let _ = write_message(
                        input,
                        json!({"jsonrpc":"2.0","id":next_id,"method":"shutdown"}),
                    );
                    let deadline = std::time::Instant::now() + Duration::from_millis(400);
                    while let Some(timeout) =
                        deadline.checked_duration_since(std::time::Instant::now())
                        && let Ok(message) = messages.recv_timeout(timeout)
                    {
                        if matches!(message, Message::Incoming(value) if value["id"].as_u64() == Some(next_id))
                        {
                            let _ = notify(input, "exit", Value::Null);
                            break;
                        }
                    }
                }
                break;
            }
            Message::ReadError(error) => bail!("{error}"),
            Message::Incoming(value) => {
                if let Some(method) = value["method"].as_str() {
                    if let Some(id) = value.get("id") {
                        let result = match method {
                            "workspace/configuration" => {
                                let length =
                                    value["params"]["items"].as_array().map_or(0, Vec::len);
                                json!(vec![Value::Null; length])
                            }
                            "workspace/workspaceFolders" => json!([{"uri":root,"name":name}]),
                            "window/workDoneProgress/create"
                            | "client/registerCapability"
                            | "client/unregisterCapability" => Value::Null,
                            _ => {
                                write_message(
                                    input,
                                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}}),
                                )?;
                                continue;
                            }
                        };
                        write_message(input, json!({"jsonrpc":"2.0","id":id,"result":result}))?;
                    } else if method == "textDocument/publishDiagnostics"
                        && let Some(event) = diagnostics(&value["params"], &opened)
                    {
                        let _ = events.send_blocking(event);
                    }
                } else if let Some(id) = value["id"].as_u64() {
                    if id == 1 && !ready {
                        if let Some(error) = value.get("error") {
                            bail!("Инициализация rust-analyzer: {error}");
                        }
                        let encoding =
                            match value["result"]["capabilities"]["positionEncoding"].as_str() {
                                Some("utf-8") => Encoding::Utf8,
                                Some("utf-32") => Encoding::Utf32,
                                _ => Encoding::Utf16,
                            };
                        notify(input, "initialized", json!({}))?;
                        ready = true;
                        let _ = events.send_blocking(Event::Ready(encoding));
                        for command in waiting.drain(..) {
                            send_command(input, command, &mut opened, &mut pending, &mut next_id)?;
                        }
                    } else if let Some(query) = pending.remove(&id) {
                        let _ = events.send_blocking(response(query, value));
                    }
                }
            }
            command if ready => {
                send_command(input, command, &mut opened, &mut pending, &mut next_id)?
            }
            command => waiting.push(command),
        }
    }
    Ok(())
}

fn send_command(
    input: &mut ChildStdin,
    message: Message,
    opened: &mut HashMap<String, u64>,
    pending: &mut HashMap<u64, Query>,
    next_id: &mut u64,
) -> Result<()> {
    match message {
        Message::Open(uri, snapshot) => {
            notify(
                input,
                "textDocument/didOpen",
                json!({
                    "textDocument":{"uri":uri,"languageId":"rust","version":snapshot.version,"text":snapshot.text()}
                }),
            )?;
            opened.insert(uri, snapshot.version);
        }
        Message::Change(uri, snapshot) => {
            if let Some(version) = opened.get_mut(&uri)
                && *version < snapshot.version
            {
                notify(
                    input,
                    "textDocument/didChange",
                    json!({
                        "textDocument":{"uri":uri,"version":snapshot.version},
                        "contentChanges":[{"text":snapshot.text()}]
                    }),
                )?;
                *version = snapshot.version;
            }
        }
        Message::Save(uri) => notify(
            input,
            "textDocument/didSave",
            json!({"textDocument":{"uri":uri}}),
        )?,
        Message::Close(uri) => {
            notify(
                input,
                "textDocument/didClose",
                json!({"textDocument":{"uri":uri}}),
            )?;
            opened.remove(&uri);
            pending.retain(|_, query| query.uri != uri);
        }
        Message::Request(query) => {
            let (method, params) = match query.kind {
                Request::Definition | Request::Completion => (
                    match query.kind {
                        Request::Definition => "textDocument/definition",
                        _ => "textDocument/completion",
                    },
                    json!({"textDocument":{"uri":query.uri},"position":query.position}),
                ),
                Request::Formatting => (
                    "textDocument/formatting",
                    json!({"textDocument":{"uri":query.uri},"options":{"tabSize":4,"insertSpaces":true}}),
                ),
            };
            write_message(
                input,
                json!({
                    "jsonrpc":"2.0","id":*next_id,"method":method,
                    "params":params
                }),
            )?;
            pending.insert(*next_id, query);
            *next_id += 1;
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn diagnostics(params: &Value, opened: &HashMap<String, u64>) -> Option<Event> {
    let uri = params["uri"].as_str()?.to_owned();
    let version = params["version"]
        .as_u64()
        .or_else(|| opened.get(&uri).copied())?;
    let items = params["diagnostics"]
        .as_array()?
        .iter()
        .filter_map(|item| {
            Some(Diagnostic {
                range: serde_json::from_value(item["range"].clone()).ok()?,
                message: item["message"].as_str()?.to_owned(),
                severity: item["severity"].as_u64().unwrap_or(3),
            })
        })
        .collect();
    Some(Event::Diagnostics {
        uri,
        version,
        items,
    })
}

fn response(query: Query, value: Value) -> Event {
    let Query {
        uri,
        version,
        caret,
        context,
        kind,
        ..
    } = query;
    if let Some(message) = value["error"]["message"].as_str() {
        return Event::RequestError {
            uri,
            version,
            caret,
            context,
            kind,
            message: message.to_owned(),
        };
    }
    let result = &value["result"];
    match kind {
        Request::Definition => {
            let target = if let Some(items) = result.as_array() {
                items.iter().find_map(location)
            } else {
                location(result)
            };
            Event::Definition {
                uri,
                version,
                caret,
                context,
                target,
            }
        }
        Request::Completion => {
            let items = result
                .as_array()
                .or_else(|| result["items"].as_array())
                .into_iter()
                .flatten()
                .filter_map(completion)
                .take(100)
                .collect();
            Event::Completion {
                uri,
                version,
                caret,
                context,
                items,
            }
        }
        Request::Formatting => {
            let edits = if result.is_null() {
                Ok(Vec::new())
            } else {
                serde_json::from_value(result.clone())
            };
            match edits {
                Ok(edits) => Event::Formatting {
                    uri,
                    version,
                    edits,
                },
                Err(error) => Event::RequestError {
                    uri,
                    version,
                    caret,
                    context,
                    kind,
                    message: format!("Некорректный ответ форматирования: {error}"),
                },
            }
        }
    }
}

/// Applies the server response as one editor operation so undo restores the entire document.
pub fn apply_formatting(
    document: &mut Document,
    encoding: Encoding,
    edits: Vec<TextEdit>,
) -> Result<bool> {
    let mut edits = edits
        .into_iter()
        .map(|edit| {
            let start = encoding.byte(document, edit.range.start);
            let end = encoding.byte(document, edit.range.end);
            if start > end
                || encoding.position(document, start) != edit.range.start
                || encoding.position(document, end) != edit.range.end
            {
                bail!("Некорректный диапазон форматирования");
            }
            Ok((
                start..end,
                edit.new_text.replace("\r\n", "\n").replace('\r', "\n"),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let Some((first, _)) = edits.first() else {
        return Ok(false);
    };
    let start = first.start;
    let mut end = start;
    let mut replacement = String::new();
    let original = document.selection();
    let mut anchor = None;
    let mut head = None;
    for (range, text) in edits {
        if range.start < end {
            bail!("Пересекающиеся правки форматирования");
        }
        replacement.push_str(&document.slice(end..range.start));
        let output_start = start + replacement.len();
        for (byte, mapped) in [(original.anchor, &mut anchor), (original.head, &mut head)] {
            if mapped.is_none() && byte < range.end {
                *mapped = Some(if byte < range.start {
                    output_start - (range.start - byte).min(output_start)
                } else {
                    let mut offset = (byte - range.start).min(text.len());
                    while !text.is_char_boundary(offset) {
                        offset -= 1;
                    }
                    output_start + offset
                });
            }
        }
        replacement.push_str(&text);
        end = range.end;
    }
    if document.slice(start..end) == replacement {
        return Ok(false);
    }
    let output_end = start + replacement.len();
    document.replace_and_select(
        start..end,
        &replacement,
        Selection {
            anchor: anchor.unwrap_or_else(|| output_end + original.anchor.saturating_sub(end)),
            head: head.unwrap_or_else(|| output_end + original.head.saturating_sub(end)),
        },
    );
    Ok(true)
}

fn location(item: &Value) -> Option<Location> {
    let uri = item["targetUri"]
        .as_str()
        .or_else(|| item["uri"].as_str())?;
    let path = Url::parse(uri).ok()?.to_file_path().ok()?;
    let range = item
        .get("targetSelectionRange")
        .or_else(|| item.get("range"))?;
    let position = serde_json::from_value(range["start"].clone()).ok()?;
    Some(Location { path, position })
}

fn completion(item: &Value) -> Option<Completion> {
    if item["insertTextFormat"].as_u64() == Some(2) {
        return None;
    }
    let label = item["label"].as_str()?.to_owned();
    let edit = &item["textEdit"];
    let text = edit["newText"]
        .as_str()
        .or_else(|| item["insertText"].as_str())
        .unwrap_or(&label)
        .to_owned();
    let range = edit
        .get("range")
        .or_else(|| edit.get("insert"))
        .and_then(|range| serde_json::from_value(range.clone()).ok());
    let additional_edits = item["additionalTextEdits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edit| {
            Some((
                serde_json::from_value(edit["range"].clone()).ok()?,
                edit["newText"].as_str()?.to_owned(),
            ))
        })
        .collect();
    Some(Completion {
        label,
        text,
        range,
        additional_edits,
    })
}

fn notify(input: &mut impl Write, method: &str, params: Value) -> Result<()> {
    write_message(
        input,
        json!({"jsonrpc":"2.0","method":method,"params":params}),
    )
}

fn write_message(input: &mut impl Write, value: Value) -> Result<()> {
    let bytes = serde_json::to_vec(&value)?;
    write!(input, "Content-Length: {}\r\n\r\n", bytes.len())?;
    input.write_all(&bytes)?;
    input.flush()?;
    Ok(())
}

fn read_message(input: &mut impl BufRead) -> Result<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "сервер закрыл канал").into());
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let length = length
        .filter(|length| *length <= 64 * 1024 * 1024)
        .context("Некорректная длина сообщения LSP")?;
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_round_trip_across_encodings() {
        let doc = Document::new("abc\nя🦀z");
        for (encoding, column) in [
            (Encoding::Utf8, 6),
            (Encoding::Utf16, 3),
            (Encoding::Utf32, 2),
        ] {
            assert_eq!(encoding.position(&doc, 10), Position::new(1, column));
            assert_eq!(encoding.byte(&doc, Position::new(1, column)), 10);
        }
    }

    #[test]
    fn frames_use_byte_length_and_keep_message_boundaries() -> Result<()> {
        let first = json!({"message":"🦀"});
        let second = json!({"message":"ёж"});
        let mut bytes = Vec::new();
        write_message(&mut bytes, first.clone())?;
        write_message(&mut bytes, second.clone())?;
        let mut input = bytes.as_slice();
        assert_eq!(read_message(&mut input)?, first);
        assert_eq!(read_message(&mut input)?, second);
        Ok(())
    }

    #[test]
    #[ignore = "requires rust-analyzer with rust-src and rustfmt"]
    fn rust_analyzer_serves_definition_completion_and_diagnostics() -> Result<()> {
        use std::{fs, time::Instant};

        use editor_core::Selection;

        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        // Use a normal Win32 path for the same URI conversion the workspace uses.
        #[cfg(windows)]
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        fs::create_dir(root.join("src"))?;
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='artstorm_lsp_test'\nversion='0.1.0'\nedition='2024'\n",
        )?;
        let path = root.join("src/main.rs");
        let text = "fn greeting() -> u32 { 7 }\nfn main() { let x: bool = greeting(); }\n";
        fs::write(&path, text)?;
        let uri = file_uri(&path).context("Could not encode fixture path")?;
        let mut document = Document::new(text);
        let caret = text.rfind("greeting").unwrap() + 4;
        document.select(Selection::caret(caret));
        let (client, events) = Client::start(root);
        client.open(uri.clone(), document.snapshot());

        let mut encoding = None;
        let mut definition = false;
        let mut completion = false;
        let mut diagnostic = false;
        let mut formatting = false;
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut next_request = Instant::now();
        while Instant::now() < deadline {
            while let Ok(event) = events.try_recv() {
                match event {
                    Event::Ready(value) => encoding = Some(value),
                    Event::Failed(error) => bail!("{error}"),
                    Event::Definition {
                        target: Some(target),
                        ..
                    } => {
                        definition |= target.path == path && target.position == Position::new(0, 3);
                    }
                    Event::Completion { items, .. } => {
                        completion |= items.iter().any(|item| item.label.starts_with("greeting"));
                    }
                    Event::Diagnostics { items, .. } => {
                        diagnostic |= items.iter().any(|item| item.severity == 1);
                    }
                    Event::Formatting { edits, .. } if !edits.is_empty() => {
                        let mut formatted = Document::new(text);
                        formatting = apply_formatting(&mut formatted, encoding.unwrap(), edits)?;
                        assert!(
                            formatted
                                .snapshot()
                                .text()
                                .contains("\n    let x: bool = greeting();\n")
                        );
                        formatted.undo();
                        assert_eq!(formatted.snapshot().text(), text);
                    }
                    _ => {}
                }
            }
            if definition && completion && diagnostic && formatting {
                return Ok(());
            }
            if Instant::now() >= next_request
                && let Some(encoding) = encoding
            {
                if !definition {
                    client.request(uri.clone(), &document, encoding, Request::Definition, 0);
                }
                if !completion {
                    client.request(uri.clone(), &document, encoding, Request::Completion, 0);
                }
                if !formatting {
                    client.request(uri.clone(), &document, encoding, Request::Formatting, 0);
                }
                next_request = Instant::now() + Duration::from_secs(1);
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!(
            "rust-analyzer results: definition={definition}, completion={completion}, diagnostic={diagnostic}, formatting={formatting}"
        );
    }

    #[test]
    fn formatting_applies_unicode_edits_as_one_undo_and_rejects_overlaps() -> Result<()> {
        let mut doc = Document::new("🦀 a  b!");
        doc.select(Selection::caret(doc.len()));
        let edit = |start, end, text: &str| TextEdit {
            range: LspRange::new(Position::new(0, start), Position::new(0, end)),
            new_text: text.to_owned(),
        };
        assert!(apply_formatting(
            &mut doc,
            Encoding::Utf16,
            vec![edit(7, 8, "?"), edit(4, 6, " ")]
        )?);
        assert_eq!(doc.snapshot().text(), "🦀 a b?");
        assert_eq!(doc.selection(), Selection::caret(doc.len()));
        doc.undo();
        assert_eq!(doc.snapshot().text(), "🦀 a  b!");
        assert!(
            apply_formatting(
                &mut doc,
                Encoding::Utf16,
                vec![edit(3, 5, "x"), edit(4, 6, "y")]
            )
            .is_err()
        );
        assert_eq!(doc.snapshot().text(), "🦀 a  b!");
        Ok(())
    }
}
