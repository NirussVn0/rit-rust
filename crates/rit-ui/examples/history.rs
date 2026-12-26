use rit_ui::{run_history, HistoryCommit, HistoryRef, Row, View};
fn entry(oid: &str, subject: &str, parents: &[&str]) -> HistoryCommit {
    HistoryCommit {
        oid: oid.into(),
        subject: subject.into(),
        parents: parents.iter().map(|s| s.to_string()).collect(),
    }
}
fn main() -> anyhow::Result<()> {
    run_history(
        "HEAD",
        vec![HistoryRef {
            name: "refs/heads/demo".into(),
            oid: "2222222222222222".into(),
            kind: "commit".into(),
        }],
        vec![entry("1111111111111111", "first commit", &[])],
        |name| {
            anyhow::ensure!(name == "refs/heads/demo");
            Ok(vec![
                entry(
                    "2222222222222222",
                    "merge demo",
                    &["1111111111111111", "3333333333333333"],
                ),
                entry("3333333333333333", "retained history", &[]),
            ])
        },
        |oid| {
            anyhow::ensure!(oid == "3333333333333333");
            Ok(View {
                title: "snapshot".into(),
                rows: vec![Row {
                    path: "src/ancient.rs".into(),
                    badge: "blob".into(),
                    detail: "mode 100644".into(),
                }],
            })
        },
    )
}
