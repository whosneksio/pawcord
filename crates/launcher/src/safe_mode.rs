//! Keeps a plugin or a hook that Phoenix can't live with from locking the user out of Discord.
//!
//! Each start of Phoenix is written down as a bad one before it runs, and crossed out once Phoenix has answered for
//! a minute. After two bad ones in a row, the next is in Safe Mode, see [`Mode`]. One that freezes later is bad
//! again, until it answers again. Ending Phoenix on purpose is no crash, unless it was frozen.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pawcord_plugin_api::bridge::Mode;
use pawcord_plugin_api::page::replace;

/// Bad starts in a row, as a number, in pawcord's folder.
const FILE: &str = r"state\unclean-starts";
/// So many lead to Safe Mode.
pub const LIMIT: u32 = 2;
/// How long Phoenix has to answer for a good start.
pub const HEALTHY: Duration = Duration::from_secs(60);
/// How often it is asked.
pub const POLL: Duration = Duration::from_secs(5);
/// How often in a row it has to give no answer to count as frozen. Once can be a slow moment.
const HUNG_POLLS: u32 = 2;

/// What Phoenix's windows say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pulse {
    /// It has none, such as shortly after its start.
    NoWindow,
    Answers,
    Hangs,
}

/// Something that the user should know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    Healthy,
    Frozen,
    AnswersAgain,
}

/// How one run of Phoenix goes, without files or clocks of its own.
#[derive(Debug)]
struct Session {
    /// The bad ones right before this one.
    before: u32,
    answers_since: Option<Instant>,
    hung: u32,
    healthy: bool,
    frozen: bool,
}

impl Session {
    fn new(before: u32) -> Self {
        Self {
            before,
            answers_since: None,
            hung: 0,
            healthy: false,
            frozen: false,
        }
    }

    /// The bad ones in a row, if this one ended now without being asked to.
    fn bad(&self) -> u32 {
        if self.healthy {
            self.frozen.into()
        } else {
            self.before.saturating_add(1)
        }
    }

    fn poll(&mut self, pulse: Pulse, now: Instant) -> Option<News> {
        match pulse {
            Pulse::NoWindow => {
                self.hung = 0;
                None
            }
            Pulse::Hangs => {
                self.answers_since = None;
                self.hung += 1;
                let news = self.hung >= HUNG_POLLS && !self.frozen;
                self.frozen |= news;
                news.then_some(News::Frozen)
            }
            Pulse::Answers => {
                self.hung = 0;
                let since = *self.answers_since.get_or_insert(now);
                if std::mem::take(&mut self.frozen) {
                    return Some(News::AnswersAgain);
                }
                if self.healthy || now.duration_since(since) < HEALTHY {
                    return None;
                }
                self.healthy = true;
                Some(News::Healthy)
            }
        }
    }
}

pub struct Watchdog {
    file: PathBuf,
    /// The user wants Safe Mode, whatever happened.
    asked: bool,
    session: Option<Session>,
}

impl Watchdog {
    pub fn new(data: &Path, asked: bool) -> Self {
        Self {
            file: data.join(FILE),
            asked,
            session: None,
        }
    }

    fn count(&self) -> u32 {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        text.trim().parse().unwrap_or(0)
    }

    fn write(&self, count: u32) -> bool {
        let written = replace(&self.file, count.to_string().as_bytes());
        if let Err(error) = &written {
            tracing::warn!(%error, "could not write {}", self.file.display());
        }
        written.is_ok()
    }

    /// Before Phoenix starts. Says how it should.
    pub fn begin(&mut self) -> Mode {
        let before = self.count();
        self.session = Some(Session::new(before));
        // If no crash can be counted, the next one could be the first of many.
        let written = self.write(before.saturating_add(1));
        if before > LIMIT {
            Mode::Bare
        } else if before == LIMIT || self.asked || !written {
            Mode::Safe
        } else {
            Mode::Normal
        }
    }

    /// The start that was written down last did not happen.
    pub fn cancel(&mut self) {
        if let Some(session) = self.session.take() {
            self.write(session.before);
        }
    }

    pub fn is_asked(&self) -> bool {
        self.asked
    }

    /// Whether there is a run of Phoenix to watch.
    pub fn is_watching(&self) -> bool {
        self.session.is_some()
    }

    /// One that Phoenix started itself, with what the last one had.
    pub fn go_on(&mut self) {
        let before = self.count();
        self.session = Some(Session::new(before));
        self.write(before.saturating_add(1));
    }

    pub fn poll(&mut self, pulse: Pulse, now: Instant) -> Option<News> {
        let session = self.session.as_mut()?;
        let news = session.poll(pulse, now)?;
        let bad = session.bad();
        self.write(bad);
        Some(news)
    }

    /// It was ended on purpose, by the user or by itself.
    pub fn end(&mut self) {
        if let Some(session) = self.session.take()
            && !session.frozen
        {
            self.write(0);
        }
    }

    /// It is gone, and nobody asked it to.
    pub fn crash(&mut self) {
        self.session = None;
    }

    /// For the next start, on the user's wish. Forgets all earlier ones.
    pub fn choose(&mut self, safe: bool) {
        self.asked = safe;
        self.session = None;
        self.write(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Data(PathBuf);

    impl Data {
        fn new(name: &str) -> Self {
            let name = format!("pawcord-safe-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            pawcord_plugin_api::folders::make(&folder).unwrap();
            Self(folder)
        }

        fn watchdog(&self) -> Watchdog {
            Watchdog::new(&self.0, false)
        }

        fn count(&self) -> String {
            std::fs::read_to_string(self.0.join(FILE)).unwrap()
        }
    }

    impl Drop for Data {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Polls as often as in earnest. Gives the news and the time after it.
    fn polls(dog: &mut Watchdog, from: Instant, pulse: Pulse, count: u32) -> (Vec<News>, Instant) {
        let times = (1..=count).map(|n| from + POLL * n);
        let news = times.filter_map(|now| dog.poll(pulse, now)).collect();
        (news, from + POLL * count)
    }

    #[test]
    fn two_bad_starts_lead_to_safe_mode() {
        let data = Data::new("two");
        let modes: Vec<_> = (0..5).map(|_| data.watchdog().begin()).collect();
        assert_eq!(
            modes,
            [
                Mode::Normal,
                Mode::Normal,
                Mode::Safe,
                Mode::Bare,
                Mode::Bare
            ]
        );
        assert_eq!(data.count(), "5");
    }

    #[test]
    fn a_minute_without_trouble_is_a_good_start() {
        let data = Data::new("minute");
        data.watchdog().begin();
        let mut dog = data.watchdog();
        dog.begin();
        assert_eq!(data.count(), "2");
        let start = Instant::now();
        // The time without a window does not count.
        let (news, now) = polls(&mut dog, start, Pulse::NoWindow, 20);
        assert_eq!(news, []);
        let (news, now) = polls(&mut dog, now, Pulse::Answers, 12);
        assert_eq!((news, data.count().as_str()), (vec![], "2"));
        let (news, _) = polls(&mut dog, now, Pulse::Answers, 5);
        assert_eq!(news, [News::Healthy]);
        assert_eq!(data.count(), "0");
        // A crash after that is none of the start.
        dog.crash();
        assert_eq!(data.watchdog().begin(), Mode::Normal);
        assert_eq!(data.count(), "1");
    }

    #[test]
    fn a_freeze_is_as_bad_as_a_crash() {
        let data = Data::new("freeze");
        let mut dog = data.watchdog();
        dog.begin();
        let (_, now) = polls(&mut dog, Instant::now(), Pulse::Answers, 20);
        // Once is not enough.
        let (news, now) = polls(&mut dog, now, Pulse::Hangs, 1);
        assert_eq!(news, []);
        let (_, now) = polls(&mut dog, now, Pulse::Answers, 1);
        let (news, now) = polls(&mut dog, now, Pulse::Hangs, 3);
        assert_eq!((news, data.count().as_str()), (vec![News::Frozen], "1"));
        let (news, now) = polls(&mut dog, now, Pulse::Answers, 1);
        assert_eq!(
            (news, data.count().as_str()),
            (vec![News::AnswersAgain], "0")
        );
        polls(&mut dog, now, Pulse::Hangs, 2);
        // Whoever closes a frozen Phoenix does it for that reason.
        dog.end();
        assert_eq!(data.count(), "1");

        // One that freezes before it was healthy starts its minute again.
        let mut dog = data.watchdog();
        dog.begin();
        let (_, now) = polls(&mut dog, Instant::now(), Pulse::Answers, 10);
        let (_, now) = polls(&mut dog, now, Pulse::Hangs, 2);
        let (news, now) = polls(&mut dog, now, Pulse::Answers, 12);
        assert_eq!(
            (news, data.count().as_str()),
            (vec![News::AnswersAgain], "2")
        );
        let (news, _) = polls(&mut dog, now, Pulse::Answers, 1);
        assert_eq!((news, data.count().as_str()), (vec![News::Healthy], "0"));
    }

    #[test]
    fn the_user_decides() {
        let data = Data::new("user");
        let mut dog = data.watchdog();
        dog.begin();
        dog.end();
        assert_eq!(data.count(), "0");
        let mut dog = Watchdog::new(&data.0, true);
        assert_eq!(dog.begin(), Mode::Safe);
        for _ in 0..3 {
            dog.begin();
        }
        dog.choose(false);
        assert_eq!((dog.begin(), data.count().as_str()), (Mode::Normal, "1"));
        dog.choose(true);
        assert_eq!(dog.begin(), Mode::Safe);
        // One that did not happen changes nothing.
        dog.begin();
        dog.cancel();
        assert_eq!(data.count(), "1");
        dog.begin();
        // Nothing to end twice.
        dog.end();
        dog.end();
        assert_eq!(dog.poll(Pulse::Hangs, Instant::now()), None);
        std::fs::write(data.0.join(FILE), "no number").unwrap();
        assert_eq!(data.watchdog().begin(), Mode::Normal);
    }
}
