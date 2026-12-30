//! Whole conversations: the test plays mochid over a socket, and `tests/gh`
//! plays GitHub from files with made-up repositories.

use std::path::Path;

use mochi_sdk::protocol::plugin::{CompositorState, FromPlugin, ToPlugin};
use mochi_sdk::protocol::{decode, encode};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::task::JoinHandle;

use super::*;

/// A moment `ago` seconds before now, as GitHub writes it.
fn stamp(ago: i64) -> String {
    let at = model::now() - ago;
    let (days, rest) = (at.div_euclid(86_400), at.rem_euclid(86_400));
    // Good enough to find the date: the year and month that hold the day.
    let mut date = String::new();
    'found: for year in 2020..2100 {
        for month in 1..=12 {
            let first = model::moment(&format!("{year}-{month:02}-01T00:00:00Z")) / 86_400;
            let (next_year, next) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            let after = model::moment(&format!("{next_year}-{next:02}-01T00:00:00Z")) / 86_400;
            if (first..after).contains(&days) {
                date = format!("{year}-{month:02}-{:02}", days - first + 1);
                break 'found;
            }
        }
    }
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{date}T{hour:02}:{minute:02}:{second:02}Z")
}

struct World {
    dir: PathBuf,
}

impl World {
    /// Nothing unread, one repository without runs, and no wait asked.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mochi-github-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world = Self { dir };
        world.put("notifications.head", "X-Poll-Interval: 0\r\n");
        world.json("notifications", json!([]));
        world.json("user", json!({ "login": "me" }));
        world.json(
            "user_repos",
            json!([{ "full_name": "octo/app", "default_branch": "main", "pushed_at": stamp(60) }]),
        );
        world.runs(&[]);
        world
    }

    fn put(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.dir.join(name)).unwrap();
    }

    fn json(&self, name: &str, json: Value) {
        self.put(&format!("{name}.json"), &json.to_string());
    }

    /// Sets the runs of octo/app: id, attempt, conclusion, seconds ago.
    fn runs(&self, runs: &[(u64, u64, &str, i64)]) {
        // GitHub changes the repository's push date with a push.
        self.json(
            "user_repos",
            json!([{ "full_name": "octo/app", "default_branch": "main",
                "pushed_at": stamp(runs.len() as i64) }]),
        );
        let runs: Vec<Value> = runs
            .iter()
            .map(|(id, attempt, conclusion, ago)| {
                json!({
                    "id": id, "name": "CI", "display_title": "Fix the build", "head_branch": "main",
                    "event": "push", "status": "completed", "conclusion": conclusion,
                    "workflow_id": 7, "run_number": id, "run_attempt": attempt,
                    "updated_at": stamp(*ago), "head_repository": { "full_name": "octo/app" },
                })
            })
            .collect();
        self.json(
            "repos_octo_app_actions_runs",
            json!({ "total_count": runs.len(), "workflow_runs": runs }),
        );
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    fn outside(&self) -> Outside {
        let words = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
        let dir = self.dir.to_str().unwrap();
        let gh = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/gh");
        Outside {
            gh: Gh {
                program: words(&["sh", gh.to_str().unwrap(), dir]),
            },
            open: words(&["sh", "-c", "echo \"$1\" >>\"$0/opened\"", dir]),
            memory: self.dir.join("state/github.json"),
            gap: Duration::ZERO,
            tick: Duration::from_millis(100),
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn thread(id: &str, kind: &str, reason: &str, title: &str, url: Option<&str>, ago: i64) -> Value {
    let url = url.map(|url| format!("https://api.github.com/repos/octo/app/{url}"));
    json!({
        "id": id, "unread": true, "reason": reason, "updated_at": stamp(ago),
        "last_read_at": null,
        "subject": { "title": title, "url": url, "latest_comment_url": url, "type": kind },
        "repository": { "id": 1, "full_name": "octo/app", "private": true },
        "url": format!("https://api.github.com/notifications/threads/{id}"),
    })
}

/// mochid's end of the conversation.
struct Mochid {
    lines: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    running: JoinHandle<Result<(), String>>,
    commands: u64,
    state: Value,
    /// The payloads of the notices and of the bubble since the last look.
    notices: Vec<Value>,
    bubble: Option<Value>,
    activity: u64,
}

impl Mochid {
    /// Starts the plugin and waits for its first reading.
    async fn start(world: &World, settings: Value) -> Self {
        let mut mochid = Self::hello(world, settings).await;
        while mochid.state["ready"] != true && mochid.state["problem"].is_null() {
            mochid.next().await;
        }
        mochid
    }

    async fn hello(world: &World, settings: Value) -> Self {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (reader, mut writer) = ours.into_split();
        let hello = ToPlugin::Hello {
            api: mochi_sdk::API,
            version: "test".into(),
            module: "github".into(),
            settings,
            data_dir: world.dir.clone(),
            session_dir: world.dir.clone(),
            compositor: CompositorState::default(),
        };
        writer.write_all(&encode(&hello).unwrap()).await.unwrap();
        let ctx = ModuleCtx::over(theirs).await.unwrap();
        let outside = world.outside();
        let running =
            tokio::spawn(
                async move { serve(ctx, outside).await.map_err(|error| error.to_string()) },
            );
        Self {
            lines: BufReader::new(reader).lines(),
            writer,
            running,
            commands: 0,
            state: Value::Null,
            notices: Vec::new(),
            bubble: None,
            activity: 0,
        }
    }

    async fn next(&mut self) -> FromPlugin {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .expect("the plugin said nothing")
            .unwrap()
            .expect("the plugin stopped");
        let message: FromPlugin = decode(&line).unwrap();
        match &message {
            FromPlugin::PublishState { state } => self.state = state.clone(),
            FromPlugin::Present { id, spec } => {
                self.activity = *id;
                self.notices.push(spec.payload.clone());
            }
            FromPlugin::ShowBubble { spec, .. } => self.bubble = Some(spec.payload.clone()),
            FromPlugin::HideBubble { .. } => self.bubble = None,
            _ => {}
        }
        message
    }

    async fn send(&mut self, message: ToPlugin) {
        let line = encode(&message).unwrap();
        self.writer.write_all(&line).await.unwrap();
    }

    /// Runs an action, and gives its answer.
    async fn run(&mut self, action: &str, id: &str) -> Result<String, String> {
        self.commands += 1;
        let asked = self.commands;
        let args = if id.is_empty() {
            json!({})
        } else {
            json!({ "id": id })
        };
        self.send(ToPlugin::Command {
            id: asked,
            action: action.into(),
            args: serde_json::from_value(args).unwrap(),
        })
        .await;
        loop {
            if let FromPlugin::Reply { id, output, error } = self.next().await
                && id == asked
            {
                return error.map_or(Ok(output.unwrap_or_default()), Err);
            }
        }
    }

    /// Refreshes, and gives the notices that brought.
    async fn refresh(&mut self) -> Vec<Value> {
        self.notices.clear();
        self.run("refresh", "").await.unwrap();
        std::mem::take(&mut self.notices)
    }

    async fn stop(self) {
        drop(self.writer);
        drop(self.lines);
        self.running.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn the_first_reading_is_quiet_and_a_restart_too() {
    let world = World::new("first");
    let old = thread("1", "Issue", "subscribed", "Old one", Some("issues/1"), 100);
    world.json(
        "notifications",
        json!([
            old,
            thread(
                "2",
                "PullRequest",
                "author",
                "Old two",
                Some("pulls/2"),
                200
            ),
        ]),
    );
    world.runs(&[(1, 1, "failure", 300)]);
    let mut mochid = Mochid::start(&world, json!({})).await;
    assert_eq!(mochid.refresh().await, Vec::<Value>::new());
    assert_eq!(mochid.state["count"], 2);
    assert_eq!(mochid.state["failing"], 1);
    assert_eq!(
        mochid.bubble,
        Some(json!({ "count": 2, "more": false, "failing": 1 }))
    );
    // The second reading was conditional.
    assert!(
        world.log().contains("GET notifications?per_page=50 304"),
        "{}",
        world.log()
    );
    mochid.stop().await;

    // Something new while it's off is said once it's back, the rest isn't.
    world.json(
        "notifications",
        json!([
            thread("3", "Issue", "subscribed", "New", Some("issues/3"), -5),
            old,
        ]),
    );
    let mut mochid = Mochid::start(&world, json!({})).await;
    let mut notices = std::mem::take(&mut mochid.notices);
    notices.extend(mochid.refresh().await);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["title"], "New");
    mochid.stop().await;
    let mut mochid = Mochid::start(&world, json!({})).await;
    assert_eq!(mochid.refresh().await, Vec::<Value>::new());
    mochid.stop().await;
}

#[tokio::test]
async fn the_views_get_how_long_ago_and_it_moves_on_by_itself() {
    let world = World::new("ago");
    let long = "A title that goes on for longer than the card has room for";
    world.json(
        "notifications",
        json!([
            thread("1", "Issue", "subscribed", long, Some("issues/1"), 57),
            thread("2", "Issue", "subscribed", "Two", Some("issues/2"), 7300),
            thread("3", "Issue", "subscribed", "Three", Some("issues/3"), 9000),
        ]),
    );
    world.runs(&[(1, 1, "", 200)]);
    let mut mochid = Mochid::start(&world, json!({})).await;
    let state = &mochid.state;
    assert_eq!(state["unread"][0]["when"], "just now");
    assert_eq!(state["unread"][1]["when"], "2 h ago");
    assert_eq!(state["last"].as_array().unwrap().len(), 2);
    assert_eq!(
        state["last"][0]["title"],
        "A title that goes on for longer than…"
    );
    while mochid.state["unread"][0]["when"] != "1 min ago" {
        mochid.next().await;
    }
    assert_eq!(mochid.state["repos"][0]["when"], "3 min ago");
    // Asked GitHub nothing for that.
    assert_eq!(
        world.log().matches("GET notifications").count(),
        1,
        "{}",
        world.log()
    );
    mochid.stop().await;
}

#[test]
fn the_tooltip_says_what_the_bubble_counts() {
    let text = |count: usize, more: bool, failing: usize| {
        tooltip(&json!({ "count": count, "more": more, "failing": failing }))
    };
    assert_eq!(text(3, false, 0), "3 unread on GitHub");
    assert_eq!(
        text(50, true, 1),
        "50+ unread on GitHub, CI fails in 1 repository"
    );
    assert_eq!(
        text(1, false, 2),
        "1 unread on GitHub, CI fails in 2 repositories"
    );
}

#[tokio::test]
async fn a_failed_run_is_said_once_from_both_sources() {
    let world = World::new("both");
    let mut mochid = Mochid::start(&world, json!({})).await;
    assert_eq!(mochid.bubble, None);
    let title = "CI workflow run failed for main branch";
    world.json(
        "notifications",
        json!([thread("9", "CheckSuite", "ci_activity", title, None, -4)]),
    );
    world.runs(&[(5, 1, "failure", -3)]);
    let notices = mochid.refresh().await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["title"], "CI on main");
    assert_eq!(notices[0]["tone"], "danger");
    assert_eq!(notices[0]["repo"], "octo/app");

    // A click opens the run, not the repository's list of runs.
    let activity = mochid.activity;
    mochid.send(ToPlugin::Clicked { activity }).await;
    while !world.dir.join("opened").exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    mochid.run("open", "9").await.unwrap();
    mochid.run("open", "run-5").await.unwrap();
    let opened = std::fs::read_to_string(world.dir.join("opened")).unwrap();
    assert_eq!(
        opened,
        "https://github.com/octo/app/actions/runs/5\n".repeat(3)
    );

    assert_eq!(mochid.refresh().await, Vec::<Value>::new());
    // Its second attempt fails too, then the third passes.
    world.runs(&[(5, 2, "failure", -5)]);
    assert_eq!(mochid.refresh().await.len(), 1);
    world.runs(&[(5, 3, "success", -6)]);
    // The clicked notice is gone, the second one still shows: both are said.
    let notices = mochid.refresh().await;
    assert_eq!(notices[0]["title"], "1 failed CI run, 1 branch green again");
    assert_eq!(mochid.state["failing"], 0);
    mochid.stop().await;
}

#[tokio::test]
async fn a_failure_whose_run_cannot_be_read_comes_from_the_notification() {
    let world = World::new("alone");
    let mut mochid = Mochid::start(&world, json!({})).await;
    world.put("repos_octo_app_actions_runs.status", "502 Bad Gateway");
    let title = "CI workflow run failed for main branch";
    world.json(
        "notifications",
        json!([thread("9", "CheckSuite", "ci_activity", title, None, -4)]),
    );
    let notices = mochid.refresh().await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["label"], "CI failed");
    // The run turns up later: already said.
    world.remove("repos_octo_app_actions_runs.status");
    world.runs(&[(5, 1, "failure", -3)]);
    assert_eq!(mochid.refresh().await, Vec::<Value>::new());
    assert_eq!(mochid.state["failing"], 1);
    mochid.stop().await;
}

#[tokio::test]
async fn several_new_things_make_one_notice_without_the_users_own() {
    let world = World::new("several");
    let mut mochid = Mochid::start(&world, json!({ "ignore": ["octo/secret"] })).await;
    let mut ignored = thread("4", "Issue", "subscribed", "Ignored", Some("issues/4"), -4);
    ignored["repository"]["full_name"] = json!("octo/secret");
    world.json(
        "notifications",
        json!([
            thread(
                "1",
                "PullRequest",
                "subscribed",
                "<b>One</b>",
                Some("pulls/1"),
                -4
            ),
            thread("2", "PullRequest", "author", "Two", Some("pulls/2"), -4),
            thread("3", "Issue", "subscribed", "Mine", Some("issues/3"), -4),
            thread("5", "Release", "subscribed", "v2", Some("releases/5"), -4),
            ignored,
        ]),
    );
    let opened = |who: &str| json!({ "user": { "login": who }, "created_at": stamp(-4) });
    world.json("repos_octo_app_pulls_1", opened("mona"));
    world.json("repos_octo_app_issues_3", opened("me"));
    let notices = mochid.refresh().await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["title"], "2 pull requests");
    assert_eq!(
        mochid.state["count"], 4,
        "still listed, without the ignored one"
    );
    assert!(!world.log().contains("secret"));
    mochid.stop().await;
}

#[tokio::test]
async fn only_the_read_action_writes() {
    let world = World::new("read");
    world.json(
        "notifications",
        json!([thread(
            "7",
            "Issue",
            "subscribed",
            "One",
            Some("issues/1"),
            100
        )]),
    );
    let mut mochid = Mochid::start(&world, json!({})).await;
    mochid.run("open", "7").await.unwrap();
    mochid.refresh().await;
    assert!(
        mochid
            .run("read", "8")
            .await
            .unwrap_err()
            .contains("status")
    );
    assert!(mochid.run("open", "../x").await.is_err());
    assert!(!world.log().contains("PATCH"));

    world.put("refuse", "");
    assert!(
        mochid
            .run("read", "7")
            .await
            .unwrap_err()
            .contains("refused")
    );
    assert_eq!(mochid.state["count"], 1);
    world.remove("refuse");
    mochid.run("read", "7").await.unwrap();
    assert_eq!(mochid.state["count"], 0);
    assert_eq!(mochid.bubble, None);
    // GitHub still lists it for a moment.
    mochid.refresh().await;
    assert_eq!(mochid.state["count"], 0);
    let writes = world.log().matches("PATCH notifications/threads/7").count();
    assert_eq!(writes, 2);
    mochid.stop().await;
}

#[tokio::test]
async fn problems_are_shown_and_not_hammered() {
    let world = World::new("problems");
    world.put("signed-out", "");
    let mut mochid = Mochid::start(&world, json!({})).await;
    assert!(
        mochid.state["problem"]["fix"]
            .as_str()
            .unwrap()
            .contains("gh auth login")
    );
    assert!(
        mochid
            .run("refresh", "")
            .await
            .unwrap_err()
            .contains("gh auth login")
    );
    world.remove("signed-out");
    mochid.run("refresh", "").await.unwrap();
    assert_eq!(mochid.state["problem"], Value::Null);

    world.put("offline", "");
    assert!(
        mochid
            .run("refresh", "")
            .await
            .unwrap_err()
            .contains("reached")
    );
    // Back online, it reads by itself.
    world.remove("offline");
    for icon in ["offline", "wifi"] {
        let state = json!({ "status": { "icon": icon } });
        mochid
            .send(ToPlugin::State {
                module: "network".into(),
                state,
            })
            .await;
    }
    while !mochid.state["problem"].is_null() {
        mochid.next().await;
    }

    // Through the rate limit, even a refresh asks GitHub nothing.
    world.put("notifications.status", "403 Forbidden");
    world.put("notifications.head", "X-Ratelimit-Remaining: 0\r\n");
    assert!(
        mochid
            .run("refresh", "")
            .await
            .unwrap_err()
            .contains("rate limit")
    );
    let before = world.log();
    assert!(
        mochid
            .run("refresh", "")
            .await
            .unwrap_err()
            .contains("rate limit")
    );
    assert_eq!(world.log(), before);
    mochid.stop().await;
}

#[tokio::test]
async fn a_refresh_respects_the_poll_interval() {
    let world = World::new("interval");
    world.put("notifications.head", "X-Poll-Interval: 60\r\n");
    let mut mochid = Mochid::start(&world, json!({ "ci_minutes": 0 })).await;
    let answer = mochid.run("refresh", "").await.unwrap();
    assert!(answer.contains("60 s"), "{answer}");
    assert_eq!(world.log().lines().count(), 1, "{}", world.log());
    mochid.stop().await;
}

#[tokio::test]
async fn a_wrong_repository_in_the_settings_is_an_error() {
    let world = World::new("settings");
    let mochid = Mochid::hello(&world, json!({ "ignore": ["octo"] })).await;
    let error = mochid.running.await.unwrap().unwrap_err();
    assert!(error.contains("owner/name"), "{error}");
}

#[test]
fn the_settings_file_lists_every_default() {
    let text = include_str!("../settings.toml");
    let listed: HashSet<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("# ")?.split_once(" = "))
        .map(|(key, _)| key)
        .collect();
    let settings = Settings::default();
    let debug = format!("{settings:?}");
    assert_eq!(listed.len(), debug.matches(": ").count());
    for key in listed {
        assert!(debug.contains(&format!("{key}: ")), "{key}");
    }
    assert!(settings.allows("octo/app"));
}
