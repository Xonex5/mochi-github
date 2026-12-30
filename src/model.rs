//! What GitHub's answers say: notifications, workflow runs, their pages on
//! github.com, and which repositories the settings let through.

use serde::Deserialize;

/// Seconds since 1970.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// Seconds since 1970 of a moment as GitHub writes it, always in UTC:
/// `2026-01-31T12:00:00Z`. 0 when it isn't one.
pub fn moment(text: &str) -> i64 {
    let part = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let parts = (|| {
        Some((
            part(0, 4)?,
            part(5, 7)?,
            part(8, 10)?,
            part(11, 13)?,
            part(14, 16)?,
            part(17, 19)?,
        ))
    })();
    let Some((year, month, day, hour, minute, second)) = parts else {
        return 0;
    };
    // Days from the civil calendar, with years starting in March.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    days * 86_400 + hour * 3600 + minute * 60 + second
}

/// `at` in a few words as of `now`, like `5 min ago`. Both are in seconds
/// since 1970.
pub fn ago(at: i64, now: i64) -> String {
    match (now - at) / 60 {
        ..1 => "just now".to_owned(),
        minutes @ 1..60 => format!("{minutes} min ago"),
        minutes @ 60..1440 => format!("{} h ago", minutes / 60),
        minutes => format!("{} d ago", minutes / 1440),
    }
}

/// `text` in at most `longest` characters, cut with an ellipsis. The views
/// can't cut a text themselves, except a list row's.
pub fn short(text: &str, longest: usize) -> String {
    if text.chars().count() <= longest {
        return text.to_owned();
    }
    let cut: String = text.chars().take(longest - 1).collect();
    format!("{}…", cut.trim_end())
}

/// What a notice is about; the settings turn each on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Ci,
    Green,
    Review,
    Mention,
    PullRequest,
    Issue,
    Release,
    Other,
}

impl Kind {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Ci => "error",
            Self::Green => "check_circle",
            Self::Review => "rate_review",
            Self::Mention => "alternate_email",
            Self::PullRequest => "fork_right",
            Self::Issue => "adjust",
            Self::Release => "sell",
            Self::Other => "notifications",
        }
    }

    /// `3 pull requests`, for a notice about several things.
    pub fn counted(self, count: usize) -> String {
        let (one, many) = match self {
            Self::Ci => ("failed CI run", "failed CI runs"),
            Self::Green => ("branch green again", "branches green again"),
            Self::Review => ("review request", "review requests"),
            Self::Mention => ("mention", "mentions"),
            Self::PullRequest => ("pull request", "pull requests"),
            Self::Issue => ("issue", "issues"),
            Self::Release => ("release", "releases"),
            Self::Other => ("other", "others"),
        };
        format!("{count} {}", if count == 1 { one } else { many })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub login: String,
}

/// One unread notification, from `GET /notifications`.
#[derive(Debug, Clone, Deserialize)]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub reason: String,
    pub updated_at: String,
    pub subject: Subject,
    pub repository: Named,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Named {
    pub full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Subject {
    #[serde(default)]
    pub title: String,
    pub url: Option<String>,
    pub latest_comment_url: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: String,
}

impl Thread {
    pub fn is_ci(&self) -> bool {
        self.reason == "ci_activity" || self.subject.kind == "CheckSuite"
    }

    pub fn kind(&self) -> Kind {
        if self.is_ci() {
            return Kind::Ci;
        }
        match (self.reason.as_str(), self.subject.kind.as_str()) {
            ("review_requested" | "approval_requested", _) => Kind::Review,
            ("mention" | "team_mention", _) => Kind::Mention,
            (_, "PullRequest") => Kind::PullRequest,
            (_, "Issue") => Kind::Issue,
            (_, "Release") => Kind::Release,
            _ => Kind::Other,
        }
    }

    /// What it is in a few words, before knowing what happened to it.
    pub fn label(&self) -> &'static str {
        if self.is_ci() {
            let failed = title_run(&self.subject.title).is_some_and(|run| run.failed);
            return if failed { "CI failed" } else { "CI run" };
        }
        match (self.reason.as_str(), self.subject.kind.as_str()) {
            ("review_requested", _) => "Review requested",
            ("approval_requested", _) => "Approval requested",
            ("mention", _) => "You were mentioned",
            ("team_mention", _) => "Your team was mentioned",
            ("assign", _) => "Assigned to you",
            (_, "PullRequest") => "Pull request",
            (_, "Issue") => "Issue",
            (_, "Release") => "Release",
            (_, "Discussion") => "Discussion",
            (_, "Commit") => "Commit",
            (_, "RepositoryInvitation") => "Invitation",
            (_, "RepositoryVulnerabilityAlert" | "RepositoryDependabotAlertsThread") => {
                "Security alert"
            }
            _ => "Notification",
        }
    }

    /// The page to open, worked out from the API's addresses.
    pub fn page(&self) -> String {
        let repo = &self.repository.full_name;
        let subject = &self.subject;
        let home = format!("https://github.com/{repo}");
        let page = subject.url.as_deref().and_then(web_url);
        let comment = subject.latest_comment_url.as_deref().and_then(anchor);
        let page = match (page, comment) {
            (Some(page), Some(anchor)) => format!("{page}#{anchor}"),
            (Some(page), None) => page,
            (None, _) => match subject.kind.as_str() {
                "CheckSuite" | "WorkflowRun" => format!("{home}/actions"),
                // Discussions come without an address: search for the title.
                "Discussion" => format!(
                    "{home}/discussions?discussions_q={}",
                    encoded(&subject.title)
                ),
                "Release" => format!("{home}/releases"),
                "RepositoryInvitation" => format!("{home}/invitations"),
                "RepositoryVulnerabilityAlert" | "RepositoryDependabotAlertsThread" => {
                    format!("{home}/security/dependabot")
                }
                _ => home,
            },
        };
        if openable(&page) {
            page
        } else {
            "https://github.com/notifications".to_owned()
        }
    }

    /// The API endpoint that says what last happened, for `gh api`.
    pub fn latest(&self) -> Option<&str> {
        let subject = &self.subject;
        endpoint(
            subject
                .latest_comment_url
                .as_deref()
                .or(subject.url.as_deref())?,
        )
    }
}

/// An address of GitHub's API as an endpoint for `gh api`, when it's plain.
fn endpoint(url: &str) -> Option<&str> {
    let path = url.strip_prefix("https://api.github.com/")?;
    let plain = path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/-._".contains(&byte));
    (plain && path.starts_with("repos/") && !path.contains("..")).then_some(path)
}

/// The page on github.com of something the API names, when it has one.
pub fn web_url(url: &str) -> Option<String> {
    let path = endpoint(url)?.strip_prefix("repos/")?;
    let mut parts = path.splitn(3, '/');
    let repo = format!("{}/{}", parts.next()?, parts.next()?);
    if !is_repo(&repo) {
        return None;
    }
    let rest: Vec<&str> = parts.next().unwrap_or_default().split('/').collect();
    let page = match rest.as_slice() {
        [""] => String::new(),
        ["pulls", number, ..] => format!("/pull/{number}"),
        ["issues", number] => format!("/issues/{number}"),
        ["discussions", number, ..] => format!("/discussions/{number}"),
        ["commits" | "commit", sha, ..] => format!("/commit/{sha}"),
        ["actions", "runs", id, ..] => format!("/actions/runs/{id}"),
        // The page wants the release's tag and the API gives its number.
        ["releases", ..] => "/releases".to_owned(),
        ["check-suites" | "check-runs", ..] => "/actions".to_owned(),
        _ => return None,
    };
    Some(format!("https://github.com/{repo}{page}"))
}

/// Where on the page a comment is, from its API address.
fn anchor(url: &str) -> Option<String> {
    let path = endpoint(url)?;
    let rest: Vec<&str> = path.split('/').skip(3).collect();
    match rest.as_slice() {
        ["issues", "comments", id] => Some(format!("issuecomment-{id}")),
        ["pulls", "comments", id] => Some(format!("discussion_r{id}")),
        ["pulls", _, "reviews", id] => Some(format!("pullrequestreview-{id}")),
        ["comments", id] => Some(format!("commitcomment-{id}")),
        _ => None,
    }
}

/// `text` for a URL's query.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Whether `url` may go to the browser: a plain page of github.com.
pub fn openable(url: &str) -> bool {
    url.strip_prefix("https://github.com/").is_some_and(|rest| {
        rest.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/-._~%?=&#+:@".contains(&byte))
    })
}

/// Whether `name` is `owner/name`, as GitHub spells them.
pub fn is_repo(name: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    };
    name.split_once('/')
        .is_some_and(|(owner, name)| plain(owner) && plain(name))
}

/// Whether `pattern`, `owner/name` or `owner/*`, matches `repo`. GitHub's
/// names ignore case.
pub fn matches(pattern: &str, repo: &str) -> bool {
    match pattern.strip_suffix("/*") {
        Some(owner) => repo
            .split_once('/')
            .is_some_and(|(of, _)| of.eq_ignore_ascii_case(owner)),
        None => pattern.eq_ignore_ascii_case(repo),
    }
}

/// The run a CI notification's title is about. It has no address, only
/// words: `CI workflow run failed for main branch`, or
/// `CI workflow run, Attempt #2 failed for main branch`.
#[derive(Debug, PartialEq)]
pub struct TitleRun<'a> {
    pub workflow: &'a str,
    pub branch: &'a str,
    pub attempt: u64,
    pub failed: bool,
}

pub fn title_run(title: &str) -> Option<TitleRun<'_>> {
    let (workflow, rest) = title.split_once(" workflow run")?;
    let (outcome, branch) = rest.split_once(" for ")?;
    let attempt = outcome
        .split_once("Attempt #")
        .and_then(|(_, after)| after.split_whitespace().next()?.parse().ok())
        .unwrap_or(1);
    Some(TitleRun {
        workflow,
        branch: branch.strip_suffix(" branch").unwrap_or(branch),
        attempt,
        failed: outcome.contains("failed"),
    })
}

/// What last happened to a notification's subject, from its address.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Latest {
    html_url: Option<String>,
    user: Option<User>,
    author: Option<User>,
    merged: Option<bool>,
    merged_by: Option<User>,
    closed_by: Option<User>,
    created_at: Option<String>,
    updated_at: Option<String>,
    published_at: Option<String>,
    closed_at: Option<String>,
}

/// What a notice says about a notification, once looked up.
#[derive(Debug, Default, PartialEq)]
pub struct Event {
    /// Who did it, when GitHub says.
    pub who: Option<String>,
    /// What they did, like `New pull request`.
    pub what: Option<&'static str>,
    pub page: Option<String>,
}

impl Latest {
    /// The notification has no word on who did what, so this goes by what
    /// happened within a few minutes of it.
    pub fn event(self, thread: &Thread) -> Event {
        let at = moment(&thread.updated_at);
        let near = |text: &Option<String>| {
            text.as_deref()
                .is_some_and(|text| (moment(text) - at).abs() <= 300)
        };
        let page = self.html_url.clone().filter(|url| openable(url));
        let pull = thread.subject.kind == "PullRequest";
        let comment = thread.subject.latest_comment_url.is_some()
            && thread.subject.latest_comment_url != thread.subject.url;
        let user = self.user.or(self.author);
        let (who, what) = if comment {
            if near(&self.created_at) || near(&self.updated_at) {
                (user, Some("New comment"))
            } else {
                (None, None)
            }
        } else if near(&self.closed_at) {
            if self.merged == Some(true) {
                (self.merged_by, Some("Pull request merged"))
            } else if pull {
                (self.closed_by, Some("Pull request closed"))
            } else {
                (self.closed_by, Some("Issue closed"))
            }
        } else if near(&self.created_at) || near(&self.published_at) {
            let what = match thread.subject.kind.as_str() {
                "PullRequest" => Some("New pull request"),
                "Issue" => Some("New issue"),
                "Release" => Some("New release"),
                _ => None,
            };
            (user, what)
        } else {
            (None, None)
        };
        Event {
            who: who.map(|user| user.login),
            what,
            page,
        }
    }
}

/// A repository, from `GET /user/repos` or `GET /repos/{owner}/{name}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Repo {
    pub full_name: String,
    #[serde(default)]
    pub default_branch: String,
    pub pushed_at: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Runs {
    pub workflow_runs: Vec<Run>,
}

/// One run of a workflow, at its latest attempt.
#[derive(Debug, Clone, Deserialize)]
pub struct Run {
    pub id: u64,
    pub name: Option<String>,
    pub head_branch: Option<String>,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub status: String,
    pub conclusion: Option<String>,
    #[serde(default)]
    pub workflow_id: u64,
    #[serde(default)]
    pub run_number: u64,
    #[serde(default = "first")]
    pub run_attempt: u64,
    #[serde(default)]
    pub updated_at: String,
    pub head_repository: Option<Named>,
}

fn first() -> u64 {
    1
}

impl Run {
    pub fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_deref(),
            Some("failure" | "timed_out" | "startup_failure")
        )
    }

    pub fn passed(&self) -> bool {
        self.conclusion.as_deref() == Some("success")
    }

    pub fn running(&self) -> bool {
        self.status != "completed"
    }

    pub fn workflow(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("Workflow")
    }

    /// Its branch, with the fork's name before it for a run from a fork,
    /// whose `main` isn't this repository's.
    pub fn branch(&self, repo: &str) -> String {
        let branch = self.head_branch.as_deref().unwrap_or("no branch");
        match &self.head_repository {
            Some(head) if !head.full_name.eq_ignore_ascii_case(repo) => {
                format!("{}:{branch}", head.full_name)
            }
            _ => branch.to_owned(),
        }
    }

    pub fn page(&self, repo: &str) -> String {
        format!("https://github.com/{repo}/actions/runs/{}", self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(kind: &str, reason: &str, url: Option<&str>, comment: Option<&str>) -> Thread {
        serde_json::from_value(serde_json::json!({
            "id": "1", "reason": reason, "updated_at": "2026-01-02T10:00:20Z",
            "subject": { "title": "A & B: \"x\"", "url": url, "latest_comment_url": comment, "type": kind },
            "repository": { "full_name": "octo/app" },
        }))
        .unwrap()
    }

    #[test]
    fn says_how_long_ago_in_a_few_words() {
        let text = |seconds: i64| ago(1_000_000, 1_000_000 + seconds);
        // A clock behind GitHub's too.
        assert_eq!((text(-90), text(59)), ("just now".into(), text(0)));
        assert_eq!(
            (text(60), text(3599)),
            ("1 min ago".into(), "59 min ago".into())
        );
        assert_eq!(
            (text(3600), text(86_399)),
            ("1 h ago".into(), "23 h ago".into())
        );
        assert_eq!(
            (text(86_400), text(200_000)),
            ("1 d ago".into(), "2 d ago".into())
        );
    }

    #[test]
    fn cuts_a_long_title() {
        assert_eq!(short("é three", 7), "é three");
        assert_eq!(short("one two three", 9), "one two…");
    }

    #[test]
    fn moments_are_seconds_since_1970() {
        assert_eq!(moment("1970-01-01T00:00:00Z"), 0);
        assert_eq!(moment("2000-02-29T12:30:15Z"), 951_827_415);
        assert_eq!(moment("2026-12-23T21:13:29Z"), 1_798_060_409);
        assert_eq!(moment("soon"), 0);
        assert_eq!(moment("é026-12-23T21:13:29Z"), 0);
    }

    #[test]
    fn api_addresses_become_pages() {
        fn page(kind: &str, url: Option<&str>, comment: Option<&str>) -> String {
            thread(kind, "subscribed", url, comment).page()
        }
        let api = "https://api.github.com/repos/octo/app";
        let web = "https://github.com/octo/app";
        for (kind, end, expected) in [
            ("PullRequest", "/pulls/7", "/pull/7"),
            ("Issue", "/issues/3", "/issues/3"),
            ("Commit", "/commits/abc123", "/commit/abc123"),
            ("Release", "/releases/99", "/releases"),
            ("Discussion", "/discussions/5", "/discussions/5"),
            ("WorkflowRun", "/actions/runs/12", "/actions/runs/12"),
            ("CheckSuite", "/check-suites/12", "/actions"),
        ] {
            let url = format!("{api}{end}");
            assert_eq!(
                page(kind, Some(&url), Some(&url)),
                format!("{web}{expected}")
            );
        }
        let pull = format!("{api}/pulls/7");
        for (comment, anchor) in [
            ("/issues/comments/55", "#issuecomment-55"),
            ("/pulls/comments/56", "#discussion_r56"),
        ] {
            assert_eq!(
                page("PullRequest", Some(&pull), Some(&format!("{api}{comment}"))),
                format!("{web}/pull/7{anchor}")
            );
        }
        assert_eq!(page("CheckSuite", None, None), format!("{web}/actions"));
        assert_eq!(
            page("Discussion", None, None),
            format!("{web}/discussions?discussions_q=A%20%26%20B%3A%20%22x%22")
        );
        assert_eq!(
            page("RepositoryInvitation", None, None),
            format!("{web}/invitations")
        );
        assert_eq!(page("SomethingNew", None, None), web);
        // Anything that isn't GitHub's API leads to the repository.
        assert_eq!(
            page(
                "Issue",
                Some("https://evil.example/repos/a/b/issues/1"),
                None
            ),
            web
        );
        assert_eq!(
            page("Issue", Some(&format!("{api}/issues/../../x")), None),
            web
        );
    }

    #[test]
    fn only_plain_github_pages_open() {
        assert!(openable(
            "https://github.com/octo/app/pull/7#issuecomment-1"
        ));
        for url in [
            "http://github.com/a/b",
            "https://github.com.evil.example/",
            "https://github.com@evil.example/",
            "https://api.github.com/repos/a/b",
            "https://github.com/a b",
            "https://github.com/a\n",
            "file:///etc/passwd",
            "--help",
        ] {
            assert!(!openable(url), "{url}");
        }
    }

    #[test]
    fn repositories_match_by_name_or_owner() {
        assert!(matches("Octo/App", "octo/app"));
        assert!(matches("octo/*", "octo/app"));
        assert!(!matches("oct/*", "octo/app"));
        assert!(!matches("octo/ap", "octo/app"));
        assert!(is_repo("octo/app.js"));
        for name in [
            "octo",
            "octo/app/x",
            "octo/",
            "octo/..",
            "octo/{x}",
            "a b/c",
        ] {
            assert!(!is_repo(name), "{name}");
        }
    }

    #[test]
    fn a_ci_title_names_its_run() {
        assert_eq!(
            title_run("CI workflow run failed for main branch"),
            Some(TitleRun {
                workflow: "CI",
                branch: "main",
                attempt: 1,
                failed: true
            })
        );
        assert_eq!(
            title_run("Build all workflow run, Attempt #3 failed for feat/x branch"),
            Some(TitleRun {
                workflow: "Build all",
                branch: "feat/x",
                attempt: 3,
                failed: true
            })
        );
        assert!(
            !title_run("CI workflow run cancelled for main branch")
                .unwrap()
                .failed
        );
        assert_eq!(title_run("Something else"), None);
    }

    #[test]
    fn reasons_come_before_types() {
        let kind = |kind, reason| thread(kind, reason, None, None).kind();
        assert_eq!(kind("PullRequest", "review_requested"), Kind::Review);
        assert_eq!(kind("Issue", "mention"), Kind::Mention);
        assert_eq!(kind("PullRequest", "author"), Kind::PullRequest);
        assert_eq!(kind("CheckSuite", "ci_activity"), Kind::Ci);
        assert_eq!(kind("Discussion", "subscribed"), Kind::Other);
    }

    #[test]
    fn the_latest_event_says_who_did_what() {
        let api = "https://api.github.com/repos/octo/app";
        let pull = format!("{api}/pulls/7");
        let event = |comment: &str, json: serde_json::Value| {
            serde_json::from_value::<Latest>(json)
                .unwrap()
                .event(&thread("PullRequest", "author", Some(&pull), Some(comment)))
        };
        let opened = event(
            &pull,
            serde_json::json!({
            "html_url": "https://github.com/octo/app/pull/7", "user": { "login": "mona" },
            "created_at": "2026-01-02T10:00:00Z", "closed_at": null, "merged": false }),
        );
        assert_eq!(opened.who.as_deref(), Some("mona"));
        assert_eq!(opened.what, Some("New pull request"));
        // The author isn't who merged it.
        let merged = event(
            &pull,
            serde_json::json!({
            "user": { "login": "me" }, "merged_by": { "login": "mona" }, "merged": true,
            "created_at": "2026-01-01T10:00:00Z", "closed_at": "2026-01-02T10:00:00Z" }),
        );
        assert_eq!(merged.who.as_deref(), Some("mona"));
        assert_eq!(merged.what, Some("Pull request merged"));
        // An old comment isn't what just happened.
        let comment = format!("{api}/issues/comments/5");
        let old = event(
            &comment,
            serde_json::json!({
            "user": { "login": "me" }, "created_at": "2025-01-01T10:00:00Z" }),
        );
        assert_eq!((old.who, old.what), (None, None));
    }
}
