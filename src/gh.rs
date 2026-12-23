//! Talking to GitHub through `gh api`. `gh` keeps the token: this plugin
//! never sees it, and nothing here logs a repository's name.

use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Why GitHub gave no answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Fault {
    /// `gh` isn't installed.
    Missing,
    /// `gh` has no account, or GitHub refused its token.
    SignedOut,
    /// No network, or GitHub didn't answer.
    Offline,
    /// The rate limit is used up for this long.
    Limited(Duration),
    /// Not allowed, or not there.
    Denied,
    /// An error on GitHub's side, or an answer that isn't what it should be.
    Server,
}

/// An HTTP answer, as `gh api -i` prints it.
#[derive(Debug, Default)]
pub struct Response {
    pub status: u16,
    /// By lowercased name.
    headers: HashMap<String, String>,
    pub body: String,
}

impl Response {
    /// Reads what `gh api -i` prints: the status line, the headers, an
    /// empty line and the body. `None` when it isn't that.
    fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        let mut line = || {
            let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
            rest = after;
            line.trim_end_matches('\r')
        };
        let first = line();
        if !first.starts_with("HTTP/") {
            return None;
        }
        let status = first.split_whitespace().nth(1)?.parse().ok()?;
        let mut headers = HashMap::new();
        loop {
            let line = line();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        Some(Self {
            status,
            headers,
            body: rest.to_owned(),
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub fn number(&self, name: &str) -> Option<i64> {
        self.header(name)?.parse().ok()
    }

    /// Whether there's another page after this one.
    pub fn has_next(&self) -> bool {
        self.header("link")
            .is_some_and(|link| link.contains("rel=\"next\""))
    }

    /// What to send next time, so GitHub only answers when it changed.
    pub fn validator(&self) -> Option<String> {
        // The ETag first: the notifications answer 200 to a matching
        // If-Modified-Since now and then, and an empty list has no date.
        self.header("etag")
            .map(|tag| format!("If-None-Match: {tag}"))
            .or_else(|| {
                self.header("last-modified")
                    .map(|date| format!("If-Modified-Since: {date}"))
            })
    }

    /// What an answer other than a success means.
    fn fault(&self, now: i64) -> Option<Fault> {
        match self.status {
            200..=299 | 304 => None,
            401 => Some(Fault::SignedOut),
            403 | 429 => {
                let wait = |seconds: i64| {
                    Some(Fault::Limited(Duration::from_secs(
                        seconds.clamp(60, 3600) as u64
                    )))
                };
                if let Some(seconds) = self.number("retry-after") {
                    wait(seconds)
                } else if self.number("x-ratelimit-remaining") == Some(0) {
                    wait(self.number("x-ratelimit-reset").unwrap_or(now) - now)
                } else if self.status == 429 || self.body.to_lowercase().contains("rate limit") {
                    wait(300)
                } else {
                    Some(Fault::Denied)
                }
            }
            400..=499 => Some(Fault::Denied),
            _ => Some(Fault::Server),
        }
    }
}

/// How to run `gh`.
#[derive(Debug, Clone)]
pub struct Gh {
    /// The program, and arguments that go before `api`.
    pub program: Vec<String>,
}

impl Gh {
    /// Reads `endpoint`. A 304 comes back as a response with that status.
    pub async fn get(&self, endpoint: &str, validator: Option<&str>) -> Result<Response, Fault> {
        self.request("GET", endpoint, validator).await
    }

    /// Marks a notification as read: the only thing this plugin writes.
    pub async fn mark_read(&self, thread: u64) -> Result<(), Fault> {
        self.request("PATCH", &format!("notifications/threads/{thread}"), None)
            .await
            .map(drop)
    }

    async fn request(
        &self,
        method: &str,
        endpoint: &str,
        validator: Option<&str>,
    ) -> Result<Response, Fault> {
        let Some((program, before)) = self.program.split_first() else {
            return Err(Fault::Missing);
        };
        let mut command = Command::new(program);
        command
            .args(before)
            .args(["api", "-i", "--hostname", "github.com", "--method", method])
            .args(["-H", "X-GitHub-Api-Version: 2022-11-28"]);
        if let Some(validator) = validator {
            command.args(["-H", validator]);
        }
        command
            .arg(endpoint)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .env_remove("GH_DEBUG")
            .env_remove("DEBUG")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        die_with_parent(&mut command);
        let output = match tokio::time::timeout(TIMEOUT, command.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Fault::Missing);
            }
            Ok(Err(_)) => return Err(Fault::Server),
            Err(_) => return Err(Fault::Offline),
        };
        // gh exits with an error on a 304 and on every HTTP error, and
        // prints the answer all the same: the status line tells, not the
        // exit code.
        let text = String::from_utf8_lossy(&output.stdout);
        match Response::parse(&text) {
            Some(response) => match response.fault(crate::model::now()) {
                Some(fault) => Err(fault),
                None => Ok(response),
            },
            // 4 is gh's "needs authentication". Its message isn't logged.
            None if output.status.code() == Some(4) => Err(Fault::SignedOut),
            None => Err(Fault::Offline),
        }
    }
}

/// Has the child get SIGTERM when this process dies, even killed, when
/// `kill_on_drop` can't run. The signal comes when the thread that spawned
/// the child ends, here the runtime's only thread.
fn die_with_parent(command: &mut Command) {
    // SAFETY: the closure runs in the forked child before exec, where only
    // async-signal-safe calls are allowed: prctl and getppid are. It reads
    // `parent`, a plain integer copied in.
    let parent = std::process::id();
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // The parent died before prctl: nobody will send the signal.
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_304_is_an_answer() {
        let response = Response::parse(
            "HTTP/2.0 304 Not Modified\nEtag: \"a:b\"\r\nX-Poll-Interval: 60\r\n\r\n",
        )
        .unwrap();
        assert_eq!(response.status, 304);
        assert_eq!(response.fault(0), None);
        assert_eq!(response.number("x-poll-interval"), Some(60));
        assert_eq!(
            response.validator().as_deref(),
            Some("If-None-Match: \"a:b\"")
        );
        assert!(Response::parse("").is_none());
        assert!(Response::parse("gh: something").is_none());
    }

    #[test]
    fn a_refusal_is_told_from_a_rate_limit() {
        let fault = |text: &str| Response::parse(text).unwrap().fault(1000);
        assert_eq!(
            fault(
                "HTTP/2.0 403 Forbidden\nX-Ratelimit-Remaining: 0\nX-Ratelimit-Reset: 1600\n\n{}"
            ),
            Some(Fault::Limited(Duration::from_secs(600)))
        );
        assert_eq!(
            fault("HTTP/2.0 429 Too Many Requests\nRetry-After: 90\n\n{}"),
            Some(Fault::Limited(Duration::from_secs(90)))
        );
        assert_eq!(
            fault(
                "HTTP/2.0 403 Forbidden\n\n{\"message\":\"You have exceeded a secondary rate limit\"}"
            ),
            Some(Fault::Limited(Duration::from_secs(300)))
        );
        assert_eq!(
            fault("HTTP/2.0 403 Forbidden\nX-Ratelimit-Remaining: 9\n\n{}"),
            Some(Fault::Denied)
        );
        assert_eq!(
            fault("HTTP/2.0 401 Unauthorized\n\n"),
            Some(Fault::SignedOut)
        );
        assert_eq!(fault("HTTP/2.0 502 Bad Gateway\n\n"), Some(Fault::Server));
    }
}
