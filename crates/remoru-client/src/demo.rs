//! Offline sample data for visual checks, compiled only into debug builds.
use remoru_client::{app::AppModel, sidebar::Selection, state::ConnPhase};
use remoru_protocol::{
    HarnessKind,
    hist::{HistKind, HistMessage, HistRole, HistStatus},
    part::{Part, ToolState},
    repo::{RepoInfo, RepoStatus, WorktreeInfo},
};

pub fn populate(app: &mut AppModel) {
    app.language = remoru_client::config::Language::Ja;
    app.conn.phase = ConnPhase::Connected;
    app.conn.has_connected_once = true;
    let names = ["web-frontend", "api-server", "ml-pipeline", "infra"];
    app.main.sidebar.repos = names
        .iter()
        .map(|name| RepoInfo {
            repo_id: (*name).into(),
            name: (*name).into(),
            default_branch: "main".into(),
            harness: HarnessKind::Pi,
            status: RepoStatus::Ready,
        })
        .collect();
    for (repo, trees) in [
        (
            "web-frontend",
            vec![
                ("main", true, None),
                ("fix/login-validation", false, Some("login")),
                ("feature/redesign", false, Some("redesign")),
            ],
        ),
        (
            "api-server",
            vec![("main", true, None), ("feature/auth", false, Some("auth"))],
        ),
    ] {
        app.main.sidebar.expanded.insert(repo.into());
        app.main.sidebar.trees.insert(
            repo.into(),
            trees
                .into_iter()
                .map(|(branch, is_main, session)| WorktreeInfo {
                    branch: branch.into(),
                    is_main,
                    session_id: session.map(str::to_owned),
                })
                .collect(),
        );
    }
    app.main.capabilities = vec![HarnessKind::ClaudeCode];
    app.config.chat.insert(
        "login".into(),
        remoru_client::config::ChatPref {
            harness: HarnessKind::ClaudeCode,
            model: "Opus 5.5".into(),
            effort: Some("中".into()),
        },
    );
    app.main.models.by_harness.insert(
        "claude-code".into(),
        vec![remoru_protocol::chat::AiModel {
            id: "Opus 5.5".into(),
            efforts: vec!["中".into()],
            default_effort: Some("中".into()),
        }],
    );
    app.main.sidebar.selected = Some(Selection {
        repo_id: "web-frontend".into(),
        session_id: "login".into(),
    });
    let tool = |id: &str, summary: &str| Part::Tool {
        tool_id: id.into(),
        name: String::new(),
        summary: summary.into(),
        state: ToolState::Done,
    };
    let msg = |seq, role, content: &str, parts| HistMessage {
        seq,
        role,
        kind: HistKind::Chat,
        content: content.into(),
        harness: None,
        model: None,
        effort: None,
        status: HistStatus::Complete,
        exit_code: None,
        output_bytes: None,
        output_truncated: None,
        created_at: String::new(),
        parts,
    };
    app.main.thread.history = vec![
        msg(
            1,
            HistRole::User,
            "ログイン画面でパスワードが空でも送信できてしまう。直して",
            None,
        ),
        msg(
            2,
            HistRole::User,
            "入力欄に空白だけを入れた場合も確認してください。エラーは入力欄の近くに表示し、キーボードだけでも操作できるようにしてください。修正したらテストを追加して、既存のログイン処理に影響がないことも確認してください。",
            None,
        ),
        msg(3, HistRole::Assistant, "追加の条件も確認します。", None),
        msg(
            4,
            HistRole::Assistant,
            "",
            Some(vec![
                Part::Text {
                    text: "フォームの送信処理を確認しました。空の値をはじいていないのが原因です。"
                        .into(),
                },
                tool(
                    "1",
                    "$ rg -n \"onSubmit\" src/\nsrc/pages/Login.tsx:42:  const onSubmit = async (e) => {",
                ),
                Part::FileEdit {
                    path: "src/pages/Login.tsx".into(),
                    added: 12,
                    removed: 2,
                },
                Part::FileEdit {
                    path: "src/pages/Login.test.tsx".into(),
                    added: 24,
                    removed: 0,
                },
                tool("2", "$ npm test\n✓ 18 passed (1.9s)"),
                Part::Text {
                    text: "入力チェックを追加し、テストも足しました。全部通っています。".into(),
                },
            ]),
        ),
    ];
    app.main.thread.history_session = Some("login".into());
}
