//! Hearing of a change to a Gmail account within a moment of it.
//!
//! Gmail tells a connection that waits in `IDLE` about new mail some twenty
//! or thirty seconds late, and only about the folder that is open. Its API
//! answers "what has changed since" at once and for the whole account, in one
//! small question, and the sign-in an account has for IMAP is good for it.
//!
//! So this asks, every couple of seconds, over a connection that stays open.
//! It is only the bell: what changed is still fetched over IMAP, by the
//! watcher in [`crate::idle`], which goes on waiting in `IDLE` as well. Where
//! the API cannot be had, because the project behind the sign-in has it
//! switched off or a network is in the way, that is what is left, and mail
//! comes as it did before.
//!
//! The question costs 2 of the 6,000 units a minute Google allows a person.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::Value;

use crate::config::{AccountConfig, Credentials, Security};
use crate::http::Line;
use crate::oauth::Issuer;
use crate::stream::within;

/// How often to ask while a window of PeakMail is showing, and while none is.
const SHOWING: Duration = Duration::from_secs(2);
const AWAY: Duration = Duration::from_secs(10);

/// How long an answer may take. The questions before have shown the way to be
/// open, so one that takes longer is asked again on a new connection.
const PATIENCE: Duration = Duration::from_secs(15);

/// The same for the first question, which a connection to the mailbox waits
/// for. A network that swallows it must not hold up the mail.
const FIRST_PATIENCE: Duration = Duration::from_secs(5);

/// The pauses after a question that came to nothing: the first, doubled each
/// time up to the longest.
const REST_FIRST: Duration = Duration::from_secs(10);
const REST_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The pause after Google said no to being asked at all. Somebody has to
/// change something first.
const REFUSED_REST: Duration = Duration::from_secs(60 * 60);

/// How long a token is used before the account is asked for it again, which
/// reads the stored sign-in. Under the minute of life a token has left at
/// least when it is handed out.
const TOKEN_KEPT: Duration = Duration::from_secs(50);

/// More than an answer to any question here comes to.
const MAX_ANSWER: usize = 1 << 20;

/// What a change touched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    /// Mail in the inbox, or that came to it or left it.
    pub inbox: bool,
    /// Gmail's ids (`X-GM-MSGID`) of the messages whose star was set or taken
    /// away. No count of a folder shows that.
    pub starred: HashSet<u64>,
    /// Mail was put in another tab of the inbox.
    pub tabs: bool,
}

impl Touched {
    /// When what changed is not known, or is too much to go through.
    fn anything() -> Self {
        Self { inbox: true, starred: HashSet::new(), tabs: false }
    }
}

enum Answer {
    Nothing,
    Changed(Touched),
}

/// Why a question came to nothing.
#[derive(Debug)]
enum Trouble {
    /// Asking again later may help.
    Passing(anyhow::Error),
    /// It will not until somebody changes something.
    Refused(String),
}

impl From<anyhow::Error> for Trouble {
    fn from(error: anyhow::Error) -> Self {
        Trouble::Passing(error)
    }
}

/// Where a token comes from: the account's sign-in, or a test.
enum Tokens {
    Account(Box<AccountConfig>),
    Fixed(String),
}

/// One Gmail account's bell.
pub struct Bell {
    tokens: Tokens,
    host: String,
    port: u16,
    security: Security,
    token: Option<(String, Instant)>,
    line: Option<Line>,
    /// The number of the last change known here, as Gmail counts them.
    since: Option<String>,
    /// Not to be asked before then.
    resting: Option<Instant>,
    rest: Option<Duration>,
    /// The last question was answered.
    answers: bool,
}

impl Bell {
    /// A bell for an account, if it is one of Gmail's that signed in with
    /// Google. An app password opens the mailbox and not the API.
    pub fn of(config: &AccountConfig) -> Option<Self> {
        let ours = crate::imap::is_gmail(config) && config.auth.issuer() == Some(Issuer::Google);
        // The token goes nowhere but to Google, whatever the settings say.
        ours.then(|| {
            Self::with(Tokens::Account(Box::new(config.clone())), "gmail.googleapis.com", 443, Security::Tls)
        })
    }

    /// One that asks a server of a test's.
    #[doc(hidden)]
    pub fn at_loopback(port: u16) -> Self {
        Self::with(Tokens::Fixed("token".into()), "127.0.0.1", port, Security::Plaintext)
    }

    fn with(tokens: Tokens, host: &str, port: u16, security: Security) -> Self {
        Self {
            tokens,
            host: host.into(),
            port,
            security,
            token: None,
            line: None,
            since: None,
            resting: None,
            rest: None,
            answers: false,
        }
    }

    /// Whether changes are being heard of this way at the moment.
    pub fn answers(&self) -> bool {
        self.answers
    }

    /// Notes where the account is now, so that what happens from here on is
    /// told of. Before the mailbox is looked into, or a change between the two
    /// would be missed.
    pub async fn begin(&mut self) {
        if self.since.is_none() && !self.rests() {
            let host = self.host.clone();
            let found = within(FIRST_PATIENCE, &host, async { Ok(self.position().await) }).await;
            let found = found.unwrap_or_else(|e| Err(e.into()));
            self.settle(found.map(|()| Answer::Nothing));
        }
    }

    /// Asks until something has changed, and says what.
    ///
    /// Dropped halfway it has lost nothing: a change is only counted as known
    /// once it was handed over.
    pub async fn rings(
        &mut self,
        showing: &impl Fn() -> bool,
        sleep: &impl Fn(Duration) -> BoxFuture<'static, ()>,
    ) -> Touched {
        let mut waited = Duration::ZERO;
        loop {
            // In short steps, so that a window brought back is caught up with
            // at once.
            sleep(SHOWING).await;
            waited += SHOWING;
            if waited < AWAY && !showing() {
                continue;
            }
            waited = Duration::ZERO;
            if let Some(touched) = self.ask().await {
                return touched;
            }
        }
    }

    /// Asks once. None: nothing has changed, or there was no answer.
    pub async fn ask(&mut self) -> Option<Touched> {
        if self.rests() {
            return None;
        }
        let host = self.host.clone();
        let answer = within(PATIENCE, &host, async { Ok(self.changes().await) }).await;
        self.settle(answer.unwrap_or_else(|e| Err(e.into())))
    }

    fn rests(&self) -> bool {
        self.resting.is_some_and(|until| Instant::now() < until)
    }

    /// Takes an answer in, and decides when to ask again after none.
    fn settle(&mut self, answer: Result<Answer, Trouble>) -> Option<Touched> {
        let pause = match answer {
            Ok(answer) => {
                if !self.answers {
                    log::info!("Gmail's API tells of changes");
                }
                (self.answers, self.rest, self.resting) = (true, None, None);
                return match answer {
                    Answer::Nothing => None,
                    Answer::Changed(touched) => Some(touched),
                };
            }
            Err(Trouble::Refused(reason)) => {
                log::warn!("Gmail's API cannot be asked for changes, which come later without it: {reason}");
                REFUSED_REST
            }
            Err(Trouble::Passing(error)) => {
                if self.answers {
                    log::info!("Gmail's API does not answer: {error:#}");
                }
                self.rest.map_or(REST_FIRST, |last| (last * 2).min(REST_LIMIT))
            }
        };
        (self.answers, self.line, self.token) = (false, None, None);
        self.rest = Some(pause.min(REST_LIMIT));
        self.resting = Some(Instant::now() + pause);
        None
    }

    /// Finds out where the account is now.
    async fn position(&mut self) -> Result<(), Trouble> {
        let profile = self.get("profile?fields=historyId").await?.context("no such account")?;
        self.since = Some(position_in(&profile)?);
        Ok(())
    }

    async fn changes(&mut self) -> Result<Answer, Trouble> {
        const WANTED: &str = "nextPageToken,historyId,history(\
            messagesAdded/message/labelIds,messagesDeleted/message/labelIds,\
            labelsAdded(labelIds,message(id,labelIds)),labelsRemoved(labelIds,message(id,labelIds)))";

        let Some(since) = self.since.clone() else {
            // Whatever happened before this was told to nobody.
            self.position().await?;
            return Ok(Answer::Changed(Touched::anything()));
        };
        let question = format!("history?startHistoryId={since}&maxResults=100&fields={WANTED}");
        let Some(answer) = self.get(&question).await? else {
            // Longer ago than Gmail remembers.
            self.since = None;
            self.position().await?;
            return Ok(Answer::Changed(Touched::anything()));
        };
        let changes = answer["history"].as_array().map_or(&[][..], Vec::as_slice);
        if changes.is_empty() {
            return Ok(Answer::Nothing);
        }
        let touched = match answer["nextPageToken"].is_string() {
            true => Touched::anything(),
            false => touched_by(changes),
        };
        self.since = Some(position_in(&answer)?);
        Ok(Answer::Changed(touched))
    }

    /// Asks one question of the API. None is its "not found".
    async fn get(&mut self, question: &str) -> Result<Option<Value>, Trouble> {
        let token = self.token().await?;
        let target = format!("/gmail/v1/users/me/{question}");
        let headers = [("Authorization".to_string(), format!("Bearer {token}"))];

        // Taken out while it is in use: dropped halfway, the rest of an answer
        // would be read as the next one.
        let mut reply = None;
        if let Some(mut line) = self.line.take() {
            // One that was quiet for a while may have been closed.
            reply = line.get(&target, &headers, MAX_ANSWER).await.ok().map(|reply| (reply, line));
        }
        let (reply, line) = match reply {
            Some(both) => both,
            None => {
                let mut line = Line::open(&self.host, self.port, self.security).await?;
                (line.get(&target, &headers, MAX_ANSWER).await?, line)
            }
        };
        if line.is_open() {
            self.line = Some(line);
        }

        let body: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
        match reply.status {
            200 => Ok(Some(body)),
            404 => Ok(None),
            status => Err(trouble(status, &body)),
        }
    }

    async fn token(&mut self) -> Result<String> {
        if let Some((token, since)) = &self.token
            && since.elapsed() < TOKEN_KEPT
        {
            return Ok(token.clone());
        }
        let token = match &self.tokens {
            Tokens::Fixed(token) => token.clone(),
            Tokens::Account(config) => match config.credentials().await? {
                Credentials::Bearer(token) => token,
                Credentials::Password(_) => anyhow::bail!("not signed in with Google"),
            },
        };
        self.token = Some((token.clone(), Instant::now()));
        Ok(token)
    }
}

fn position_in(answer: &Value) -> Result<String> {
    // A number in quotes, and kept as that. It goes into the next question.
    let id = answer["historyId"].as_str().filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    Ok(id.context("Gmail did not say where the account is")?.to_string())
}

/// What a refusal means for asking again.
fn trouble(status: u16, body: &Value) -> Trouble {
    let error = &body["error"];
    let reasons: Vec<&str> = error["details"]
        .as_array()
        .into_iter()
        .chain(error["errors"].as_array())
        .flatten()
        .filter_map(|detail| detail["reason"].as_str())
        .collect();
    let said = format!("HTTP {status} {}", reasons.join(", "));
    // Too many questions is a 403 as well as a 429.
    let hurried = reasons.iter().any(|reason| {
        let reason = reason.to_ascii_lowercase().replace('_', "");
        reason.contains("limitexceeded") || reason.contains("quotaexceeded")
    });
    match status {
        400 | 403 if !hurried => Trouble::Refused(said),
        _ => Trouble::Passing(anyhow::anyhow!(said)),
    }
}

/// Which mail a list of changes is about.
fn touched_by(changes: &[Value]) -> Touched {
    let mut touched = Touched::default();
    let has = |labels: &Value, wanted: &str| {
        labels.as_array().is_some_and(|labels| labels.iter().any(|label| label == wanted))
    };
    for change in changes {
        for kind in ["messagesAdded", "messagesDeleted", "labelsAdded", "labelsRemoved"] {
            for one in change[kind].as_array().into_iter().flatten() {
                let (labels, message) = (&one["labelIds"], &one["message"]);
                // A message that carries no label says nothing about where it
                // is: archived, or not told.
                touched.inbox |= has(labels, "INBOX")
                    || has(&message["labelIds"], "INBOX")
                    || message["labelIds"].is_null() && labels.is_null();
                // The labels that were set or taken away, not all it has: mail
                // that arrives is asked about when it is fetched.
                touched.tabs |= labels.as_array().is_some_and(|labels| {
                    labels.iter().any(|label| label.as_str().is_some_and(|label| label.starts_with("CATEGORY_")))
                });
                if has(labels, "STARRED")
                    && let Some(id) = message["id"].as_str().and_then(|id| u64::from_str_radix(id, 16).ok())
                {
                    touched.starred.insert(id);
                }
            }
        }
    }
    touched
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures::io::{AsyncReadExt, AsyncWriteExt};
    use serde_json::json;

    use super::*;

    /// Answers one question after another, and notes each with the number of
    /// the connection it came over. After `per_line` it hangs up without a
    /// word, as a server does that has waited long enough.
    fn api(per_line: usize, answers: Vec<(u16, Value)>) -> (u16, Arc<Mutex<Vec<(usize, String)>>>) {
        let listener = smol::block_on(smol::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let notes = asked.clone();
        std::thread::spawn(move || {
            smol::block_on(async move {
                let mut answers = answers.into_iter();
                for number in 1.. {
                    let Ok((mut socket, _)) = listener.accept().await else { return };
                    for _ in 0..per_line {
                        let mut raw = Vec::new();
                        let mut buffer = [0; 2048];
                        while !raw.ends_with(b"\r\n\r\n") {
                            match socket.read(&mut buffer).await {
                                Ok(read) if read > 0 => raw.extend_from_slice(&buffer[..read]),
                                _ => break,
                            }
                        }
                        let raw = String::from_utf8(raw).unwrap();
                        let Some(target) = raw.split(' ').nth(1) else { break };
                        assert!(raw.contains("Authorization: Bearer token\r\n"), "{raw}");
                        notes.lock().unwrap().push((number, target.to_string()));
                        let Some((status, body)) = answers.next() else { return };
                        let body = body.to_string();
                        let reply = format!(
                            "HTTP/1.1 {status} x\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                            body.len()
                        );
                        socket.write_all(reply.as_bytes()).await.unwrap();
                    }
                }
            })
        });
        (port, asked)
    }

    fn arrived(at: &str) -> Value {
        json!({ "historyId": at, "history": [{ "messagesAdded": [{ "message": { "labelIds": ["UNREAD", "INBOX"] } }] }] })
    }

    #[test]
    fn a_change_is_told_of_once_and_over_one_connection() {
        let (port, asked) = api(
            10,
            vec![
                (200, json!({ "historyId": "100" })),
                (200, json!({ "historyId": "104" })),
                (200, arrived("107")),
                (200, json!({ "historyId": "107" })),
            ],
        );
        let mut bell = Bell::at_loopback(port);
        smol::block_on(async {
            bell.begin().await;
            assert!(bell.answers());
            assert_eq!(bell.ask().await, None);
            assert_eq!(bell.ask().await, Some(Touched { inbox: true, ..Touched::default() }));
            assert_eq!(bell.ask().await, None);
        });
        let asked = asked.lock().unwrap();
        assert!(asked.iter().all(|(line, _)| *line == 1), "{asked:?}");
        let from: Vec<_> =
            asked.iter().skip(1).map(|(_, target)| target.split(['=', '&']).nth(1).unwrap()).collect();
        // Not moved on by an answer without a change in it, which may be ahead
        // of what Gmail lists.
        assert_eq!(from, ["100", "100", "107"]);
    }

    #[test]
    fn a_connection_that_was_closed_meanwhile_is_made_again() {
        let (port, asked) =
            api(1, vec![(200, json!({ "historyId": "100" })), (200, arrived("101")), (200, json!({}))]);
        let mut bell = Bell::at_loopback(port);
        smol::block_on(async {
            bell.begin().await;
            assert!(bell.ask().await.is_some());
            assert_eq!(bell.ask().await, None);
        });
        assert!(bell.answers(), "none of it was a failure");
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_position_gmail_has_forgotten_means_anything_may_have_changed() {
        let (port, _) = api(
            10,
            vec![(200, json!({ "historyId": "1" })), (404, json!({})), (200, json!({ "historyId": "900" }))],
        );
        let mut bell = Bell::at_loopback(port);
        smol::block_on(async {
            bell.begin().await;
            assert_eq!(bell.ask().await, Some(Touched::anything()));
        });
        assert_eq!(bell.since.as_deref(), Some("900"));
    }

    #[test]
    fn a_refusal_is_not_asked_about_again_for_an_hour() {
        let off = json!({ "error": { "details": [{ "reason": "SERVICE_DISABLED" }] } });
        let (port, asked) = api(10, vec![(403, off)]);
        let mut bell = Bell::at_loopback(port);
        smol::block_on(async {
            bell.begin().await;
            assert_eq!(bell.ask().await, None);
            assert_eq!(bell.ask().await, None);
        });
        assert!(!bell.answers());
        assert_eq!(asked.lock().unwrap().len(), 1);
        assert!(bell.resting.unwrap() > Instant::now() + REFUSED_REST - Duration::from_secs(60));
    }

    #[test]
    fn too_many_questions_are_no_refusal() {
        for reason in ["rateLimitExceeded", "userRateLimitExceeded", "RATE_LIMIT_EXCEEDED", "quotaExceeded"] {
            let body = json!({ "error": { "errors": [{ "reason": reason }] } });
            assert!(matches!(trouble(403, &body), Trouble::Passing(_)), "{reason}");
        }
        assert!(matches!(trouble(429, &json!({})), Trouble::Passing(_)));
        assert!(matches!(trouble(401, &json!({})), Trouble::Passing(_)));
        assert!(matches!(trouble(503, &json!({})), Trouble::Passing(_)));
        assert!(matches!(trouble(403, &json!({})), Trouble::Refused(_)));
    }

    #[test]
    fn each_failure_waits_longer_than_the_last_and_an_answer_ends_that() {
        let mut bell = Bell::at_loopback(1);
        let mut waits = Vec::new();
        for _ in 0..8 {
            bell.settle(Err(anyhow::anyhow!("no network").into()));
            waits.push(bell.rest.unwrap());
        }
        assert_eq!(waits[0], REST_FIRST);
        assert!(waits.is_sorted());
        assert_eq!(waits[7], REST_LIMIT);
        bell.settle(Ok(Answer::Nothing));
        assert!(!bell.rests() && bell.rest.is_none());
    }

    #[test]
    fn what_was_touched_is_read_from_the_labels() {
        let read_elsewhere = json!([{ "labelsRemoved": [
            { "labelIds": ["UNREAD"], "message": { "id": "1a", "labelIds": ["Label_3"] } }
        ] }]);
        assert_eq!(touched_by(read_elsewhere.as_array().unwrap()), Touched::default());

        let archived = json!([{ "labelsRemoved": [
            { "labelIds": ["INBOX"], "message": { "id": "1a", "labelIds": ["CATEGORY_UPDATES"] } }
        ] }]);
        assert!(touched_by(archived.as_array().unwrap()).inbox);

        let starred = json!([{ "labelsAdded": [
            { "labelIds": ["STARRED"], "message": { "id": "19b5a0c2f1d3e4aa", "labelIds": ["STARRED", "SENT"] } }
        ] }]);
        let touched = touched_by(starred.as_array().unwrap());
        assert!(!touched.inbox);
        assert_eq!(touched.starred, HashSet::from([0x19b5a0c2f1d3e4aa]));

        let moved = json!([{ "labelsAdded": [
            { "labelIds": ["CATEGORY_PERSONAL"], "message": { "id": "1a", "labelIds": ["INBOX", "CATEGORY_PERSONAL"] } }
        ] }]);
        assert!(touched_by(moved.as_array().unwrap()).tabs);
        let arrived = json!([{ "messagesAdded": [
            { "message": { "id": "1a", "labelIds": ["INBOX", "CATEGORY_UPDATES"] } }
        ] }]);
        assert!(!touched_by(arrived.as_array().unwrap()).tabs);

        let deleted = json!([{ "messagesDeleted": [{ "message": {} }] }]);
        assert!(touched_by(deleted.as_array().unwrap()).inbox, "it does not say where from");
    }

    #[test]
    fn only_an_account_signed_in_with_google_has_one() {
        let account = |text: &str| -> AccountConfig {
            crate::Config { accounts: vec![toml::from_str(text).unwrap()], ..Default::default() }.accounts.remove(0)
        };
        let common = "name = \"a\"\nemail = \"a@example.com\"\nsmtp_host = \"smtp.gmail.com\"\n";
        let google = account(&format!("{common}imap_host = \"imap.gmail.com\"\nauth = \"google-oauth\""));
        assert!(Bell::of(&google).is_some());
        let password = account(&format!("{common}imap_host = \"imap.gmail.com\""));
        assert!(Bell::of(&password).is_none());
        let elsewhere = account(&format!("{common}imap_host = \"imap.example.com\"\nauth = \"google-oauth\""));
        assert!(Bell::of(&elsewhere).is_none());
    }

    #[test]
    fn nobody_looking_is_asked_for_less_often() {
        let (port, asked) = api(100, vec![(200, json!({ "historyId": "1" })); 1]);
        let count = |showing: bool| {
            let slept = std::cell::Cell::new(0);
            let mut bell = Bell::at_loopback(port);
            // Resting, so that a question costs nothing and is only counted.
            bell.resting = Some(Instant::now() + REFUSED_REST);
            let sleep = |_: Duration| -> BoxFuture<'static, ()> {
                slept.set(slept.get() + 1);
                match slept.get() > 10 {
                    true => Box::pin(std::future::pending()),
                    false => Box::pin(std::future::ready(())),
                }
            };
            let seen = std::cell::Cell::new(0);
            let showing = || {
                seen.set(seen.get() + 1);
                showing
            };
            smol::block_on(async {
                let asking = std::pin::pin!(bell.rings(&showing, &sleep));
                futures::future::select(asking, smol::Timer::after(Duration::from_millis(20))).await;
            });
            seen.get()
        };
        // Of ten steps, away asks at every fifth without looking for a window.
        assert_eq!(count(true), 10);
        assert_eq!(count(false), 8);
        assert!(asked.lock().unwrap().is_empty());
    }
}
