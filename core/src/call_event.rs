//! Call events shown in the chat log: "Amy requested a call", "You joined the call", "Call between You
//! and Amy ended. Lasted 5 minutes". Pure data and wording; the engine says when they happen and the
//! UI shows the text. There is no audio/video kind: a call can change from one to the other.

use crate::identity::UserId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    /// Direct chat: `by` rang.
    Requested { by: UserId },
    /// Direct chat: `by` picked up.
    Accepted { by: UserId },
    /// Direct chat: `by` turned the call down.
    Declined { by: UserId },
    /// Group chat: `who` joined the call (the first one starts it).
    Joined { who: UserId },
    /// Group chat: `who` left the call, which goes on.
    Left { who: UserId },
    /// The call is over (the last one left, or the other hung up) after `secs` seconds of talking.
    Ended { between: Vec<UserId>, secs: u64 },
}

impl CallEvent {
    /// The line for the chat log. `me` is shown as "You"; `name_of` gives everybody else's name.
    pub fn text(&self, me: &UserId, name_of: impl Fn(&UserId) -> String) -> String {
        let who = |id: &UserId| if id == me { "You".to_string() } else { name_of(id) };
        match self {
            CallEvent::Requested { by } => format!("{} requested a call", who(by)),
            CallEvent::Accepted { by } => format!("{} accepted the call request", who(by)),
            CallEvent::Declined { by } => format!("{} declined the call request", who(by)),
            CallEvent::Joined { who: id } => format!("{} joined the call", who(id)),
            CallEvent::Left { who: id } => format!("{} left the call", who(id)),
            CallEvent::Ended { between, secs } => {
                let names: Vec<String> = between.iter().map(who).collect();
                format!("Call between {} ended. Lasted {}", join_names(&names), duration_text(*secs))
            }
        }
    }

    /// Does this event count as an unread item when its chat is not on screen? Only a call request from
    /// somebody else does: that is the incoming call (a missed one stays visible as unread).
    pub fn counts_as_unread(&self, me: &UserId) -> bool {
        matches!(self, CallEvent::Requested { by } if by != me)
    }
}

/// "A", "A and B", "A, B and C".
pub fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {}", first.join(", "), last),
    }
}

/// "less than a second", "1 second", "45 seconds", "5 minutes", "5 minutes 12 seconds", "2 hours 3 minutes".
pub fn duration_text(secs: u64) -> String {
    let unit = |n: u64, name: &str| format!("{n} {name}{}", if n == 1 { "" } else { "s" });
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    match (h, m, s) {
        (0, 0, 0) => "less than a second".to_string(),
        (0, 0, s) => unit(s, "second"),
        (0, m, 0) => unit(m, "minute"),
        (0, m, s) => format!("{} {}", unit(m, "minute"), unit(s, "second")),
        (h, 0, _) => unit(h, "hour"),
        (h, m, _) => format!("{} {}", unit(h, "hour"), unit(m, "minute")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(s: &str) -> UserId {
        UserId(s.to_string())
    }

    fn name_of(id: &UserId) -> String {
        match id.0.as_str() {
            "amy" => "Amy".into(),
            "bob" => "Bob".into(),
            other => other.into(),
        }
    }

    #[test]
    fn durations_read_naturally() {
        let cases = [
            (0, "less than a second"),
            (1, "1 second"),
            (45, "45 seconds"),
            (60, "1 minute"),
            (300, "5 minutes"),
            (312, "5 minutes 12 seconds"),
            (3600, "1 hour"),
            (3601, "1 hour"),
            (3661, "1 hour 1 minute"),
            (7380, "2 hours 3 minutes"),
        ];
        for (secs, text) in cases {
            assert_eq!(duration_text(secs), text, "{secs} s");
        }
    }

    #[test]
    fn names_are_joined_with_commas_and_and() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(join_names(&names(&[])), "");
        assert_eq!(join_names(&names(&["A"])), "A");
        assert_eq!(join_names(&names(&["A", "B"])), "A and B");
        assert_eq!(join_names(&names(&["A", "B", "C"])), "A, B and C");
    }

    #[test]
    fn every_event_has_its_line_and_you_for_me() {
        let me = uid("me");
        let text = |e: CallEvent| e.text(&me, name_of);
        assert_eq!(text(CallEvent::Requested { by: uid("amy") }), "Amy requested a call");
        assert_eq!(text(CallEvent::Requested { by: me.clone() }), "You requested a call");
        assert_eq!(text(CallEvent::Accepted { by: uid("amy") }), "Amy accepted the call request");
        assert_eq!(text(CallEvent::Declined { by: me.clone() }), "You declined the call request");
        assert_eq!(text(CallEvent::Joined { who: uid("bob") }), "Bob joined the call");
        assert_eq!(text(CallEvent::Left { who: me.clone() }), "You left the call");
        let ended = CallEvent::Ended { between: vec![me.clone(), uid("amy"), uid("bob")], secs: 300 };
        assert_eq!(text(ended), "Call between You, Amy and Bob ended. Lasted 5 minutes");
        let short = CallEvent::Ended { between: vec![me.clone(), uid("amy")], secs: 0 };
        assert_eq!(text(short), "Call between You and Amy ended. Lasted less than a second");
    }

    #[test]
    fn only_a_request_from_somebody_else_counts_as_unread() {
        let me = uid("me");
        assert!(CallEvent::Requested { by: uid("amy") }.counts_as_unread(&me));
        assert!(!CallEvent::Requested { by: me.clone() }.counts_as_unread(&me));
        assert!(!CallEvent::Accepted { by: uid("amy") }.counts_as_unread(&me));
        assert!(!CallEvent::Joined { who: uid("amy") }.counts_as_unread(&me));
        assert!(!CallEvent::Ended { between: vec![uid("amy")], secs: 5 }.counts_as_unread(&me));
    }
}
