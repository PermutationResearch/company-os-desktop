//! A ballot stores the randomized order once. Later catalog refreshes must
//! never change which exact model receives the vote.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Vote {
    First,
    Second,
    Tie,
    Neither,
}

impl Vote {
    pub(super) fn winner<T>(self, displayed: &[T; 2]) -> Option<&T> {
        match self {
            Vote::First => Some(&displayed[0]),
            Vote::Second => Some(&displayed[1]),
            Vote::Tie | Vote::Neither => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Vote;

    #[test]
    fn vote_uses_display_order_after_shuffle() {
        let shown = ["second model", "first model"];
        assert_eq!(Vote::Second.winner(&shown), Some(&"first model"));
        assert_eq!(Vote::First.winner(&shown), Some(&"second model"));
    }

    #[test]
    fn no_pick_does_not_replace_a_preference() {
        assert_eq!(Vote::Tie.winner(&[1, 2]), None);
        assert_eq!(Vote::Neither.winner(&[1, 2]), None);
    }
}
