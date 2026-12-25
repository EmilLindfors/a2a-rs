//! The page tokens both stores list tasks with.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::domain::{A2AError, ListTasksParams};

/// The last task on a page: the time of its status, and its id.
///
/// Tasks are listed newest status first, and by descending id where two carry
/// the same time, so these two values are a position in the list. The next page
/// is what comes after it. An offset cannot say that: a task that is created or
/// changes while a client pages moves to the front, and every task behind it
/// is then one further along than the offset assumed.
#[derive(Debug, PartialEq)]
pub(super) struct PagePosition {
    /// As the store itself writes a time, because the comparison it goes into
    /// has to be exact to whatever precision the store keeps.
    pub(super) at: String,
    pub(super) id: String,
}

impl PagePosition {
    /// The position `params` asks to continue from. An empty token is no token:
    /// proto3 has no difference between the two.
    pub(super) fn requested(params: &ListTasksParams) -> Result<Option<Self>, A2AError> {
        params
            .page_token
            .as_deref()
            .filter(|token| !token.is_empty())
            .map(|token| Self::from_token(token).ok_or_else(unknown_page_token))
            .transpose()
    }

    pub(super) fn to_token(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{}|{}", self.at, self.id))
    }

    fn from_token(token: &str) -> Option<Self> {
        let token = String::from_utf8(URL_SAFE_NO_PAD.decode(token).ok()?).ok()?;
        // A time has no `|` in it. An id, which the caller may have chosen, can.
        let (at, id) = token.split_once('|')?;
        Some(Self {
            at: at.to_string(),
            id: id.to_string(),
        })
    }
}

/// Refuse a page token this store did not write, an offset from a version that
/// counted them included. Starting over from the first page instead would have
/// a client list the same tasks forever.
pub(super) fn unknown_page_token() -> A2AError {
    A2AError::ValidationError {
        field: "page_token".to_string(),
        message: "is not a token from an earlier page".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_reads_back_as_the_position_it_was_written_from() {
        for id in ["task-1", "a|b", "", "é 任务"] {
            let position = PagePosition {
                at: "2026-12-25 08:00:00.123".to_string(),
                id: id.to_string(),
            };
            let token = position.to_token();
            assert!(
                token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "{token} goes into a query string as it is"
            );
            assert_eq!(PagePosition::from_token(&token), Some(position));
        }
    }
}
