use super::*;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::cell::RefCell;

#[test]
fn drafts_stay_with_their_pr_and_thread() {
    let mut panel = Panel {
        repo: "org/demo".into(),
        details: Some(Details::new(pull(), vec![], vec![])),
        ..Default::default()
    };
    panel.draft.document = editor_core::Document::new("общий");
    panel.switch_target(Target::Reply(20));
    assert!(panel.draft.document.is_empty());
    panel.draft.document = editor_core::Document::new("ответ");
    panel.switch_target(Target::General);
    assert_eq!(panel.draft.document.snapshot().text(), "общий");
    panel.clear_details();
    let mut other = pull();
    other.number = 43;
    panel.details = Some(Details::new(other, vec![], vec![]));
    panel.switch_target(Target::Reply(20));
    assert!(panel.draft.document.is_empty());
    panel.clear_details();
    panel.details = Some(Details::new(pull(), vec![], vec![]));
    panel.switch_target(Target::Reply(20));
    assert_eq!(panel.draft.document.snapshot().text(), "ответ");
}

fn pull_json() -> Value {
    json!({"title":"Example","number":42,"head":{"ref":"topic","sha":"abcdef"},
        "base":{"ref":"main","sha":"123456"},"state":"open","user":{"login":"dev"}})
}

fn pull() -> Pull {
    serde_json::from_value(pull_json()).unwrap()
}

fn file() -> File {
    File{filename:"src/new.rs".into(), previous_filename:Some("src/old.rs".into()),
        additions:2,deletions:2,patch:Some("@@ -4,3 +4,3 @@\n ctx\n-old\n+new\n tail\n@@ -90 +90 @@ code\n-old2\n\\ No newline at end of file\n+новый".into())}
}

fn note(extra: Value) -> Note {
    let mut value = json!({"id":10,"path":"src/new.rs","side":"RIGHT"});
    for (k, v) in extra.as_object().unwrap() {
        value[k] = v.clone();
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn jumps_to_correct_side_and_hunk_across_rename() {
    let d = Details::new(pull(), vec![file()], vec![]);
    for (data, index, text) in [
        (
            json!({"line":5,"side":"LEFT","path":"src/old.rs"}),
            2,
            "-old",
        ),
        (json!({"line":5}), 3, "+new"),
        (json!({"line":90}), 8, "+новый"),
        (json!({"line":4}), 1, " ctx"),
    ] {
        let patch = d.jump(&note(data));
        assert_eq!(patch.file, Some(0));
        assert_eq!(patch.selected, Some(index));
        assert_eq!(patch.rows[index].text, text);
    }
    let patch = d.file(0);
    assert_eq!(patch.rows[1].anchor(), Some((Side::Right, 4)));
    assert_eq!(patch.rows[2].anchor(), Some((Side::Left, 5)));
    assert_eq!(patch.rows[7].anchor(), None);
    assert_eq!(patch.rows[0].anchor(), None);
}

#[test]
fn outdated_notes_never_jump_to_reused_line_numbers() {
    let d = Details::new(pull(), vec![file()], vec![]);
    for metadata in [
        json!({"line":null,"original_line":5}),
        json!({"line":99,"original_line":5}),
        json!({"path":"gone","line":5}),
    ] {
        let mut n = note(metadata);
        n.diff_hunk = Some("@@ -5 +5 @@\n-before\n+historical".into());
        let patch = d.jump(&n);
        assert!(patch.file.is_none());
        assert_eq!(patch.rows[patch.selected.unwrap()].text, "+historical");
    }
    assert_eq!(d.jump(&note(json!({}))).file, Some(0));
}

#[derive(Default)]
struct Fixture {
    posts: RefCell<Vec<(String, Value)>>,
}

impl Api for Fixture {
    fn request(&self, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        if let Some(body) = body {
            self.posts.borrow_mut().push((path.into(), body));
            return Ok(vec![]);
        }
        let data = match path {
            "pulls?state=closed&sort=updated&direction=desc&per_page=30&page=2" => {
                json!([pull_json()])
            }
            "pulls/42" => pull_json(),
            "pulls/42/files?per_page=100&page=1" => {
                json!([{"filename":"binary","additions":0,"deletions":0}])
            }
            "issues/42/comments?per_page=100&page=1" => {
                json!([{"id":11,"body":"question","created_at":"2020-03"}])
            }
            "pulls/42/reviews?per_page=100&page=1" => {
                json!([{"id":12,"state":"APPROVED","submitted_at":"2020-04"},{"id":13,"state":"COMMENTED","body":""}])
            }
            "pulls/42/comments?per_page=100&page=1" => json!([
                {"id":20,"path":"a","body":"root","created_at":"2020-01"},
                {"id":21,"path":"a","body":"reply","created_at":"2020-05","in_reply_to_id":20}
            ]),
            "items?per_page=100&page=1" => json!(vec![1; 100]),
            "items?per_page=100&page=2" => json!([2]),
            _ => bail!("unexpected request {path}"),
        };
        Ok(serde_json::to_vec(&data)?)
    }
}

#[test]
fn load_pages_reviews_and_thread_replies() -> Result<()> {
    let api = Fixture::default();
    assert_eq!(api.list(true, 2)?[0].number, 42);
    let d = api.details(42)?;
    assert_eq!(
        d.notes.iter().map(|n| n.id).collect::<Vec<_>>(),
        [20, 21, 11, 12]
    );
    assert!(d.file(0).rows.is_empty());
    assert_eq!(api.pages::<usize>("items")?[100], 2);
    Ok(())
}

#[test]
fn post_general_reply_and_inline_comments_only_to_intended_target() -> Result<()> {
    let api = Fixture::default();
    let line = |head: &str, base: &str| Target::Line {
        head: head.into(),
        base: base.into(),
        path: "src/тест.rs".into(),
        side: Side::Left,
        line: 5,
    };
    let pr = pull();
    assert!(api.publish(&pr, &Target::General, "  ").is_err());
    assert!(
        api.publish(&pr, &line("stale", "123456"), "wrong head")
            .is_err()
    );
    assert!(
        api.publish(&pr, &line("abcdef", "stale"), "wrong base")
            .is_err()
    );
    api.publish(&pr, &Target::General, "общий\nкомментарий")?;
    api.publish(&pr, &Target::Reply(20), "reply")?;
    api.publish(&pr, &line("abcdef", "123456"), "code")?;
    let posts = api.posts.into_inner();
    assert_eq!(
        posts,
        vec![
            (
                "issues/42/comments".to_string(),
                json!({"body":"общий\nкомментарий"})
            ),
            (
                "pulls/42/comments".to_string(),
                json!({"body":"reply","in_reply_to":20})
            ),
            (
                "pulls/42/comments".to_string(),
                json!({"body":"code","commit_id":"abcdef","line":5,"side":"LEFT","path":"src/тест.rs"})
            ),
        ]
    );
    Ok(())
}
