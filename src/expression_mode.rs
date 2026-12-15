//! Only automatic mode accepts conversational expression changes.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExpressionMode {
    #[default]
    Automatic,
    Fixed,
}

impl ExpressionMode {
    pub(crate) fn next_from_reply<T>(self, tagged: Option<T>, neutral: T) -> Option<T> {
        match self {
            Self::Automatic => Some(tagged.unwrap_or(neutral)),
            Self::Fixed => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_is_the_initial_setting_and_follows_each_reply() {
        assert_eq!(ExpressionMode::default(), ExpressionMode::Automatic);
        assert_eq!(
            ExpressionMode::default().next_from_reply(Some("smile"), "neutral"),
            Some("smile")
        );
    }

    #[test]
    fn an_untagged_reply_clears_the_previous_automatic_expression() {
        assert_eq!(
            ExpressionMode::Automatic.next_from_reply(None, "neutral"),
            Some("neutral")
        );
    }

    #[test]
    fn neither_tagged_nor_untagged_replies_replace_a_fixed_face() {
        assert_eq!(
            ExpressionMode::Fixed.next_from_reply(Some("smile"), "neutral"),
            None
        );
        assert_eq!(ExpressionMode::Fixed.next_from_reply(None, "neutral"), None);
    }
}
