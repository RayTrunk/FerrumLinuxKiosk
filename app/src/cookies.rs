//! Answers cookie banners with the rules of autoconsent, see cookies/. The script runs in a world
//! of its own in every frame, asks for its rules and reports what it did.
use crate::config::CookieBanner;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const SCRIPT: &str = include_str!("../cookies/consent.js");
/// Line 1: rules for every page, line 2: rules for frames, then one line for every website.
const RULES: &str = include_str!("../cookies/rules.txt");
pub const WORLD: &str = "flk-cookies";
pub const BINDING: &str = "flkCookies";
/// Some pages load again right after the answer and ask once more. This must not go on forever.
const AT_ONCE: Duration = Duration::from_secs(10);
const REPEATS: u32 = 3;
const PAUSE: Duration = Duration::from_secs(10 * 60);

/// A script to run for a message, in which world.
#[derive(Debug, PartialEq)]
pub enum Reply {
    /// In the world of the cookie script.
    Tell(String),
    /// In the world of the page. The result goes back with this ID.
    Check(String, Value),
}

#[derive(Default)]
pub struct Cookies {
    /// The frame of every world of the cookie script, and the page's own world of every frame.
    frames: HashMap<(String, i64), String>,
    pages: HashMap<(String, String), i64>,
    last_banner: Option<Duration>,
    repeats: u32,
    paused_until: Duration,
}

impl Cookies {
    /// Remembers a world that has just been created. True for a new world of the cookie script.
    pub fn world(&mut self, session: &str, context: &Value) -> bool {
        let (Some(id), Some(frame)) = (context["id"].as_i64(), context["auxData"]["frameId"].as_str()) else {
            return false;
        };
        if context["auxData"]["isDefault"] == true {
            self.pages.insert((session.into(), frame.into()), id);
        } else if context["name"] == WORLD {
            self.frames.insert((session.into(), id), frame.into());
            return true;
        }
        false
    }

    /// Forgets one world, or all worlds of a session.
    pub fn gone(&mut self, session: &str, context: Option<i64>) {
        let gone = |of: &str, id: i64| of == session && context.is_none_or(|c| c == id);
        self.frames.retain(|(of, id), _| !gone(of, *id));
        self.pages.retain(|(of, _), id| !gone(of, *id));
    }

    /// The page's own world of the frame in which the cookie script has the world `context`.
    pub fn page(&self, session: &str, context: i64) -> Option<i64> {
        let frame = self.frames.get(&(session.into(), context))?;
        self.pages.get(&(session.into(), frame.clone())).copied()
    }

    pub fn message(&mut self, wanted: CookieBanner, message: &Value, now: Duration) -> Option<Reply> {
        match message["type"].as_str()? {
            "init" => {
                if message["top"] == true {
                    let again = self.last_banner.take().is_some_and(|at| now < at + AT_ONCE);
                    self.repeats = if again { self.repeats + 1 } else { 0 };
                    if self.repeats == REPEATS {
                        eprintln!("[flk] The page keeps showing its cookie banner, it is left alone for a while");
                        self.paused_until = now + PAUSE;
                    }
                }
                (now >= self.paused_until)
                    .then(|| start(wanted, message))
                    .flatten()
                    .map(Reply::Tell)
            }
            // Reported before the answer, the page may be gone afterwards.
            "popupFound" => {
                self.last_banner = Some(now);
                None
            }
            "eval" => Some(Reply::Check(message["code"].as_str()?.into(), message["id"].clone())),
            "optOutResult" | "optInResult" => {
                let done = message["result"] == true;
                eprintln!(
                    "[flk] Cookie banner {}: {}",
                    message["cmp"],
                    if done { "answered" } else { "may still be there" }
                );
                None
            }
            _ => None,
        }
    }

    /// Another page was configured.
    pub fn reset(&mut self) {
        (self.last_banner, self.repeats, self.paused_until) = (None, 0, Duration::ZERO);
    }
}

fn start(wanted: CookieBanner, message: &Value) -> Option<String> {
    let action = match wanted {
        CookieBanner::Off => return None,
        CookieBanner::Reject => "optOut",
        CookieBanner::Accept => "optIn",
    };
    let config = json!({"autoAction": action, "heuristicMode": "reject"});
    let mut lines = RULES.lines();
    let (every, frames) = (lines.next()?, lines.next()?);
    let mut rules = vec![if message["top"] == true { every } else { frames }];
    let sites: Vec<_> = message["rules"].as_array()?.iter().filter_map(Value::as_u64).collect();
    rules.extend(lines.zip(0..).filter(|(_, n)| sites.contains(n)).map(|(rule, _)| rule));
    Some(format!(
        "flkConsent({{type:'initResp',config:{config},rules:{{autoconsent:[{}]}}}})",
        rules.join(",")
    ))
}

/// Tells the cookie script what a check in the page has found.
pub fn found(id: &Value, result: bool) -> String {
    format!("flkConsent({})", json!({"type": "evalResp", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_are_complete() {
        let mut lines = 0;
        for line in RULES.lines() {
            let rules: Vec<Value> = serde_json::from_str(&format!("[{line}]")).unwrap();
            assert!(!rules.is_empty());
            lines += 1;
        }
        assert!(lines > 1000);
        assert!(SCRIPT.starts_with("/* autoconsent ") && SCRIPT.contains(BINDING));
    }

    #[test]
    fn a_page_gets_its_rules() {
        let mut cookies = Cookies::default();
        let mut ask = |wanted, message: Value| cookies.message(wanted, &message, Duration::ZERO);
        let page = json!({"type": "init", "top": true, "rules": [2]});
        assert_eq!(ask(CookieBanner::Off, page.clone()), None);
        let Some(Reply::Tell(script)) = ask(CookieBanner::Accept, page) else {
            panic!()
        };
        assert!(script.contains("\"optIn\""));
        assert!(script.contains(RULES.lines().nth(4).unwrap()) && !script.contains(RULES.lines().nth(3).unwrap()));
        let Some(Reply::Tell(frame)) = ask(CookieBanner::Reject, json!({"type": "init", "top": false, "rules": []})) else {
            panic!()
        };
        assert!(frame.contains("\"optOut\"") && frame.len() < script.len() / 5);
    }

    #[test]
    fn a_page_that_keeps_asking_is_left_alone() {
        let ask = json!({"type": "init", "top": true, "rules": []});
        let answered = |cookies: &mut Cookies, second| {
            let at = Duration::from_secs(second);
            let answer = cookies.message(CookieBanner::Reject, &ask, at).is_some();
            if answer {
                cookies.message(CookieBanner::Reject, &json!({"type": "popupFound"}), at);
            }
            answer
        };
        let mut cookies = Cookies::default();
        assert_eq!(
            [0, 2, 4, 6, 500].map(|s| answered(&mut cookies, s)),
            [true, true, true, false, false]
        );
        assert!(answered(&mut cookies, 607));
        // A page that is loaded every minute is not a loop.
        let mut cookies = Cookies::default();
        assert!((0..20).all(|n| answered(&mut cookies, n * 60)));
    }

    #[test]
    fn checks_run_in_the_page_of_the_same_frame() {
        let mut cookies = Cookies::default();
        let context =
            |id, name: &str, frame: &str, own: bool| json!({"id": id, "name": name, "auxData": {"frameId": frame, "isDefault": own}});
        assert!(!cookies.world("s", &context(1, "", "A", true)));
        assert!(!cookies.world("s", &context(2, "", "B", true)));
        assert!(cookies.world("s", &context(3, WORLD, "B", false)));
        assert_eq!(cookies.page("s", 3), Some(2));
        assert_eq!(cookies.page("other", 3), None);
        cookies.gone("s", Some(2));
        assert_eq!(cookies.page("s", 3), None);
    }
}
