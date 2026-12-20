use super::*;
use std::fs;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Ours,
    Theirs,
    Both,
}

#[derive(Clone)]
pub enum Resolution {
    Blocks(Vec<Choice>),
    Whole(Choice),
    Manual,
}

pub struct Block {
    start: usize,
    end: usize,
    pub ours: String,
    pub theirs: String,
    pub base: Option<String>,
}

impl Block {
    pub fn result(&self, choice: Choice) -> String {
        match choice {
            Choice::Ours => self.ours.clone(),
            Choice::Theirs => self.theirs.clone(),
            Choice::Both => format!("{}{}", self.ours, self.theirs),
        }
    }
}

pub struct Conflict {
    pub change: Change,
    pub blocks: Vec<Block>,
    pub ours: String,
    pub theirs: String,
    pub manual: bool,
    disk: Option<Vec<u8>>,
    branch: String,
    head: Vec<u8>,
    merge: Vec<u8>,
}

fn marker(line: &str, width: usize) -> Option<u8> {
    let line = line.trim_end_matches(['\n', '\r']);
    let byte = *line.as_bytes().first()?;
    if !matches!(byte, b'<' | b'>' | b'|' | b'=') {
        return None;
    }
    let len = line.bytes().take_while(|&b| b == byte).count();
    (len == width && (line.len() == len || line.as_bytes()[len] == b' ')).then_some(byte)
}

fn marker_width(root: &Path, path: &Path) -> Result<usize> {
    let output = command(root)
        .args(["check-attr", "-z", "conflict-marker-size", "--"])
        .arg(path)
        .output()?;
    check(&output, false)?;
    Ok(output
        .stdout
        .split(|&b| b == 0)
        .nth(2)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(7))
}

fn parse(text: &str, width: usize) -> Option<Vec<Block>> {
    let mut blocks = Vec::new();
    let mut lines = text.split_inclusive('\n');
    let mut offset = 0;
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let Some(symbol) = marker(line, width) else {
            continue;
        };
        if symbol != b'<' {
            return None;
        }
        let mut ours = String::new();
        let mut theirs = String::new();
        let mut base = None;
        let mut incoming = false;
        loop {
            let line = lines.next()?;
            offset += line.len();
            match marker(line, width) {
                Some(b'|') if !incoming && base.is_none() => base = Some(String::new()),
                Some(b'=') if !incoming => incoming = true,
                Some(b'>') if incoming => break,
                Some(_) => return None,
                None if incoming => theirs.push_str(line),
                None => base.as_mut().unwrap_or(&mut ours).push_str(line),
            }
        }
        blocks.push(Block {
            start,
            end: offset,
            ours,
            theirs,
            base,
        });
    }
    Some(blocks)
}

fn disk(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(fs::read(path)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => bail!("Разрешение конфликта доступно только для обычных файлов"),
    }
}

fn side(root: &Path, oid: &Option<String>) -> Result<String> {
    let Some(oid) = oid else {
        return Ok("Файл удалён".into());
    };
    let out = command(root).args(["cat-file", "blob", oid]).output()?;
    check(&out, false)?;
    if out.stdout.contains(&0) {
        return Ok("Двоичный файл".into());
    }
    let mut text = String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(65536)]).into_owned();
    if out.stdout.len() > 65536 {
        text.push_str("\n… Предпросмотр сокращён")
    }
    Ok(text)
}

pub(super) fn read(root: &Path, change: &Change) -> Result<Conflict> {
    let state = status(root)?;
    if !state.changes.contains(change) {
        bail!("Конфликт изменился. Обновите Git")
    }
    let sides = change.sides.as_ref().context("Нет сторон конфликта")?;
    let disk = disk(&root.join(&change.path))?;
    let text = disk
        .as_deref()
        .filter(|bytes| !bytes.contains(&0))
        .and_then(|bytes| std::str::from_utf8(bytes).ok());
    let width = marker_width(root, &change.path)?;
    let parsed = text.and_then(|text| parse(text, width));
    let manual = parsed.as_ref().is_some_and(Vec::is_empty);
    let blocks = parsed.unwrap_or_default();
    let (ours, theirs) = if blocks.is_empty() {
        (side(root, &sides[0])?, side(root, &sides[1])?)
    } else {
        Default::default()
    };
    Ok(Conflict {
        change: change.clone(),
        blocks,
        ours,
        theirs,
        manual,
        disk,
        branch: state.branch,
        head: state.head,
        merge: state.merge_head,
    })
}

impl Conflict {
    pub(super) fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        (
            &self.branch,
            &self.head,
            &self.merge,
            &self.change.index,
            &self.disk,
        )
            .hash(&mut hash);
        hash.finish()
    }

    pub fn deleted(&self, choice: Choice) -> bool {
        self.change
            .sides
            .as_ref()
            .is_some_and(|s| s[usize::from(choice == Choice::Theirs)].is_none())
    }

    fn result(&self, choices: &[Choice]) -> Result<Vec<u8>> {
        if choices.len() != self.blocks.len() || choices.is_empty() {
            bail!("Выберите результат для каждого блока")
        }
        let bytes = self.disk.as_deref().context("Файл удалён")?;
        let mut out = Vec::new();
        let mut offset = 0;
        for (block, choice) in self.blocks.iter().zip(choices) {
            out.extend_from_slice(&bytes[offset..block.start]);
            out.extend_from_slice(block.result(*choice).as_bytes());
            offset = block.end;
        }
        out.extend_from_slice(&bytes[offset..]);
        Ok(out)
    }
}

pub fn resolve(root: &Path, preview: &Conflict, resolution: &Resolution) -> Result<String> {
    let state = status(root)?;
    let change = &preview.change;
    let path = root.join(&change.path);
    if state.branch != preview.branch
        || state.head != preview.head
        || state.merge_head != preview.merge
        || !state.changes.contains(change)
        || disk(&path)? != preview.disk
    {
        bail!("Конфликт изменился. Проверьте обновлённый файл")
    }
    match resolution {
        Resolution::Blocks(choices) => {
            let result = preview.result(choices)?;
            let mut temp =
                tempfile::NamedTempFile::new_in(path.parent().context("Не найден каталог")?)?;
            temp.write_all(&result)?;
            temp.as_file()
                .set_permissions(fs::metadata(&path)?.permissions())?;
            temp.as_file().sync_all()?;
            if disk(&path)? != preview.disk {
                bail!("Файл изменился")
            }
            temp.persist(&path)
                .context("Не удалось записать результат")?;
        }
        Resolution::Whole(Choice::Both) => bail!("Выберите одну версию файла"),
        Resolution::Whole(choice) => {
            if preview.deleted(*choice) {
                let out = command(root)
                    .args(["rm", "--"])
                    .arg(&change.path)
                    .output()?;
                check(&out, false)?;
                return Ok(output_text(&out));
            }
            let flag = if *choice == Choice::Ours {
                "--ours"
            } else {
                "--theirs"
            };
            let out = command(root)
                .args(["checkout", flag, "--"])
                .arg(&change.path)
                .output()?;
            check(&out, false)?;
        }
        Resolution::Manual if !preview.manual => {
            bail!("Удалите маркеры конфликта и сохраните файл")
        }
        Resolution::Manual => {}
    }
    let out = command(root)
        .args(["add", "--"])
        .arg(&change.path)
        .output()?;
    check(&out, false)?;
    Ok(output_text(&out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_diff3_and_rejects_broken_markers() {
        let text = concat!(
            "Heading\r\n==========\r\n<<<<<<< HEAD\r\nA\r\n",
            "||||||| base\r\nB\r\n=======\r\nC\r\n>>>>>>> topic\r\nafter"
        );
        let blocks = parse(text, 7).unwrap();
        assert_eq!(blocks[0].base.as_deref(), Some("B\r\n"));
        assert_eq!(blocks[0].result(Choice::Both), "A\r\nC\r\n");
        assert!(parse("<<<<<<< HEAD\nabc\n=======\n", 7).is_none());
        assert_eq!(
            parse("<<< HEAD\na\n===\nb\n>>> topic\n", 3).unwrap().len(),
            1
        );
    }
}
