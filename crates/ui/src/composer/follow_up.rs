//! Only offer a second action when it changes delivery. The default stays
//! non-interrupting, including on a device without queue action support.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FollowUp {
    Queue,
    SendNext,
    Steer,
}

impl FollowUp {
    pub(super) fn alternative(
        host_actions: bool,
        text_only: bool,
        steers_mid_turn: bool,
        waiting: usize,
    ) -> Option<Self> {
        if !host_actions || !text_only {
            None
        } else if steers_mid_turn {
            Some(Self::Steer)
        } else {
            (waiting > 0).then_some(Self::SendNext)
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Queue => "Queue",
            Self::SendNext => "Send next",
            Self::Steer => "Steer",
        }
    }

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Queue => "Add to the end of the queue after the current reply",
            Self::SendNext => "Prioritize this after the current reply",
            Self::Steer => "Guide the current task at the next available step",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FollowUp;

    #[test]
    fn governed_turn_offers_priority_only_with_an_existing_queue() {
        assert_eq!(FollowUp::alternative(true, true, false, 0), None);
        assert_eq!(
            FollowUp::alternative(true, true, false, 2),
            Some(FollowUp::SendNext)
        );
    }

    #[test]
    fn only_a_steerable_turn_offers_immediate_guidance() {
        assert_eq!(
            FollowUp::alternative(true, true, true, 0),
            Some(FollowUp::Steer)
        );
    }

    #[test]
    fn files_and_legacy_hosts_stay_on_the_ordinary_queue() {
        assert_eq!(FollowUp::alternative(true, false, true, 1), None);
        assert_eq!(FollowUp::alternative(false, true, true, 1), None);
    }
}
