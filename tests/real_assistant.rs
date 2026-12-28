//! One real question to the Claude program on this Mac, as the diagram asks it. It uses the plan of whoever is signed
//! in, so it only runs when asked for:
//! `cargo test --features own-claude --test real_assistant -- --ignored --nocapture`
#![cfg(feature = "own-claude")]

use swale::{
    assistant::{self, Claude, Model, Question, Reach, program::Agent},
    db::Engine,
};

#[tokio::test]
#[ignore = "asks the real Claude"]
async fn claude_on_this_mac_writes_a_query() {
    let folder = std::env::temp_dir().join(format!("swale-real-assistant-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    Reach::Program(Agent::Claude).save().unwrap();
    let claude = assistant::claude().unwrap();
    assert!(matches!(claude, Claude::Program(_)));
    let question = Question {
        request: "Write a statement that deletes every row of order_lines".into(),
        query: String::new(),
        query_error: None,
    };
    let schema = "order_lines(id integer, order_id integer)\n";
    let reply = assistant::ask(&claude, Model::Haiku, Engine::Sqlite, schema, &question).await.unwrap();
    println!("{reply:#?}");
    assert!(reply.query.to_lowercase().contains("delete from"));
    std::fs::remove_dir_all(folder).unwrap();
}
