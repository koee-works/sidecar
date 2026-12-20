//! Notes: markdown notes stored encrypted in the vault, one file per note.

use std::time::{SystemTime, UNIX_EPOCH};

use pulldown_cmark::{html, CowStr, Event, Options, Parser, Tag};
use serde::{Deserialize, Serialize};

use crate::vault::{new_id, Vault, VaultError};

const APP: &str = "notes";
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_BODY_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Unix time in milliseconds.
    pub created: u64,
    pub updated: u64,
}

#[derive(Debug, Serialize)]
pub struct NoteSummary {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub updated: u64,
}

#[derive(Debug, Deserialize)]
pub struct NoteInput {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// For updates: the `updated` value the editor started from. A mismatch means the note
    /// changed elsewhere (another tab), and the save is refused instead of overwriting it.
    pub base_updated: Option<u64>,
}

#[derive(Debug)]
pub enum NotesError {
    Vault(VaultError),
    NotFound,
    Conflict(Box<Note>),
    Invalid(String),
}

impl From<VaultError> for NotesError {
    fn from(e: VaultError) -> Self {
        NotesError::Vault(e)
    }
}

type Result<T> = std::result::Result<T, NotesError>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn validate(input: &NoteInput) -> Result<()> {
    if input.title.chars().count() > MAX_TITLE_CHARS {
        return Err(NotesError::Invalid(format!(
            "titles can be up to {MAX_TITLE_CHARS} characters"
        )));
    }
    if input.body.len() > MAX_BODY_BYTES {
        return Err(NotesError::Invalid(
            "this note is too large (512 KB at most)".into(),
        ));
    }
    Ok(())
}

fn load(vault: &Vault, id: &str) -> Result<Note> {
    let raw = vault.read(APP, id)?.ok_or(NotesError::NotFound)?;
    serde_json::from_slice(&raw)
        .map_err(|e| NotesError::Vault(VaultError::Other(anyhow::anyhow!("note {id}: {e}"))))
}

fn store(vault: &Vault, note: &Note) -> Result<()> {
    let json = zeroize::Zeroizing::new(serde_json::to_vec(note).expect("serialisable"));
    vault.write(APP, &note.id, &json)?;
    Ok(())
}

pub fn list(vault: &Vault) -> Result<Vec<NoteSummary>> {
    let mut out = Vec::new();
    for id in vault.list(APP)? {
        match load(vault, &id) {
            Ok(n) => out.push(NoteSummary {
                preview: preview(&n.body),
                id: n.id,
                title: n.title,
                updated: n.updated,
            }),
            // One damaged file shouldn't hide every other note.
            Err(e) => tracing::warn!("skipping note {id}: {e:?}"),
        }
    }
    // Newest first; ties broken by id so the order never flickers between requests.
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

pub fn get(vault: &Vault, id: &str) -> Result<Note> {
    load(vault, id)
}

pub fn create(vault: &Vault, input: NoteInput) -> Result<Note> {
    validate(&input)?;
    let now = now_ms();
    let note = Note {
        id: new_id().map_err(|e| NotesError::Vault(e.into()))?,
        title: input.title.trim().to_string(),
        body: input.body,
        created: now,
        updated: now,
    };
    store(vault, &note)?;
    Ok(note)
}

pub fn update(vault: &Vault, id: &str, input: NoteInput) -> Result<Note> {
    validate(&input)?;
    let mut note = load(vault, id)?;
    if let Some(base) = input.base_updated {
        if base != note.updated {
            return Err(NotesError::Conflict(Box::new(note)));
        }
    }
    note.title = input.title.trim().to_string();
    note.body = input.body;
    // Strictly increasing, so two saves in the same millisecond still differ.
    note.updated = now_ms().max(note.updated + 1);
    store(vault, &note)?;
    Ok(note)
}

pub fn delete(vault: &Vault, id: &str) -> Result<()> {
    if vault.delete(APP, id)? {
        Ok(())
    } else {
        Err(NotesError::NotFound)
    }
}

/// First line of text with markdown markers stripped, up to 120 characters.
/// Keep in step with firstLine() in static/app.js.
fn preview(body: &str) -> String {
    let line = body
        .lines()
        .map(preview_line)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let mut s: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        s.push('…');
    }
    s
}

/// One line without its markdown markers: headings, quotes, list and task markers, bold,
/// strikethrough and code marks. Code fences, rules and table rules come out empty.
fn preview_line(raw: &str) -> String {
    let l = raw.trim();
    if l.starts_with("```") || l.starts_with("~~~") || l.chars().all(|c| "-*_|:= \t".contains(c)) {
        return String::new();
    }
    let mut l = l.trim_start_matches(['#', '>', ' ', '\t']);
    let digits = l.len() - l.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let marker = if l.starts_with(['-', '*', '+']) {
        1
    } else if digits > 0 && l[digits..].starts_with(['.', ')']) {
        digits + 1
    } else {
        0
    };
    if marker > 0 && l[marker..].starts_with([' ', '\t']) {
        l = l[marker..].trim_start();
    }
    for task in ["[ ]", "[x]", "[X]"] {
        if let Some(rest) = l.strip_prefix(task) {
            if rest.starts_with([' ', '\t']) {
                l = rest.trim_start();
            }
        }
    }
    l.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('`', "")
        .trim()
        .to_string()
}

/// Renders markdown to HTML that is safe to insert into the page: raw HTML in the note is
/// shown as text, and links or images with scripting schemes are neutralised.
pub fn render_markdown(md: &str) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let events = Parser::new_ext(md, opts).map(|ev| match ev {
        Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    let lower: String = url
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    let scheme_ok = match lower.find(':') {
        // No scheme, or a ':' after a path/query/fragment start: a relative link.
        None => true,
        Some(i) if lower[..i].contains(['/', '?', '#']) => true,
        Some(i) => matches!(&lower[..i], "http" | "https" | "mailto"),
    };
    if scheme_ok {
        url
    } else {
        CowStr::Borrowed("#")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::KdfParams;
    use std::time::Duration;

    fn vault() -> (tempfile::TempDir, Vault) {
        let tmp = tempfile::tempdir().unwrap();
        let v = Vault::new(
            tmp.path(),
            KdfParams {
                memory_kib: 1024,
                iterations: 1,
                parallelism: 1,
            },
            Duration::from_secs(600),
        );
        v.setup("correct horse battery", crate::vault::VaultMode::Separate)
            .unwrap();
        (tmp, v)
    }

    fn input(title: &str, body: &str, base: Option<u64>) -> NoteInput {
        NoteInput {
            title: title.into(),
            body: body.into(),
            base_updated: base,
        }
    }

    #[test]
    fn preview_strips_markers() {
        assert_eq!(preview("```\ncode\n```"), "code");
        assert_eq!(preview("\n# Title"), "Title");
        assert_eq!(preview("- [ ] **Buy** milk"), "Buy milk");
        assert_eq!(preview("---\n12. ~~old~~ `new`"), "old new");
        assert_eq!(preview("| a | b |"), "| a | b |");
        assert_eq!(preview("-5 degrees"), "-5 degrees");
        assert_eq!(preview("2024 was good"), "2024 was good");
    }

    #[test]
    fn crud() {
        let (_t, v) = vault();
        let a = create(&v, input("  Shopping ", "# Milk\n- eggs", None)).unwrap();
        assert_eq!(a.title, "Shopping");
        let b = create(&v, input("Trip", "pack", None)).unwrap();
        let listed = list(&v).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed.iter().find(|n| n.id == a.id).unwrap().preview,
            "Milk"
        );

        // Notes created and edited in the same millisecond tie; make the edit clearly later.
        std::thread::sleep(std::time::Duration::from_millis(3));
        let a2 = update(&v, &a.id, input("Shopping", "bread", Some(a.updated))).unwrap();
        assert!(a2.updated > a.updated);
        assert_eq!(list(&v).unwrap()[0].id, a.id, "most recently updated first");

        // Saving from a stale editor is refused.
        assert!(matches!(
            update(&v, &a.id, input("x", "y", Some(a.updated))),
            Err(NotesError::Conflict(_))
        ));

        delete(&v, &b.id).unwrap();
        assert!(matches!(get(&v, &b.id), Err(NotesError::NotFound)));
        assert!(matches!(delete(&v, &b.id), Err(NotesError::NotFound)));
    }

    #[test]
    fn limits() {
        let (_t, v) = vault();
        let long_title = "x".repeat(MAX_TITLE_CHARS + 1);
        assert!(matches!(
            create(&v, input(&long_title, "", None)),
            Err(NotesError::Invalid(_))
        ));
        let big = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(matches!(
            create(&v, input("t", &big, None)),
            Err(NotesError::Invalid(_))
        ));
    }

    #[test]
    fn markdown_is_sanitised() {
        let html = render_markdown("<script>alert(1)</script>\n\nhi <b onclick=x>there</b>");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<b "), "{html}");
        assert!(html.contains("&lt;script&gt;"));

        let html = render_markdown("[a](javascript:alert(1)) [b]( JaVa\tScript:x) [c](https://ok.example/) [d](/rel) [e](mailto:a@b.c)");
        assert!(!html.to_lowercase().contains("javascript"), "{html}");
        assert!(html.contains(r#"href="https://ok.example/""#));
        assert!(html.contains(r#"href="/rel""#));
        assert!(html.contains(r#"href="mailto:a@b.c""#));

        let html = render_markdown("![x](data:text/html;base64,PHNjcmlwdD4=)");
        assert!(!html.contains("data:"), "{html}");

        let html = render_markdown("| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done");
        assert!(html.contains("<table>") && html.contains("checkbox"));
    }
}
