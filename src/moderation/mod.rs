//! From queued messages to moderation actions.

pub mod collect;
pub mod execute;
pub mod pipeline;
pub mod queue;
pub mod rollback;

use std::future::Future;
use std::time::Duration;

use serenity::http::HttpError;

/// The JSON error codes the moderation code tells apart.
pub mod discord_error {
    /// That user is not a member of the server.
    pub const UNKNOWN_MEMBER: isize = 10_007;
    pub const UNKNOWN_MESSAGE: isize = 10_008;
    pub const UNKNOWN_BAN: isize = 10_026;
    pub const MISSING_PERMISSIONS: isize = 50_013;
}

/// How long a Discord write may take, counting the time it waits in serenity's rate limiter. Reads keep
/// the short limit. A raid queues many writes at once, and a write that times out in the queue is recorded
/// and then never carried out.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Waits for a Discord call for at most `limit`. A call that does not answer in time is an error like
/// any other, so one hung request cannot hold up a server.
pub(crate) async fn timed<T>(
    limit: Duration,
    call: impl Future<Output = serenity::Result<T>>,
) -> serenity::Result<T> {
    tokio::time::timeout(limit, call)
        .await
        .unwrap_or(Err(serenity::Error::Other(
            "Discord did not answer in time",
        )))
}

/// The JSON error code Discord answered a request with, when that is what failed.
pub(crate) fn error_code(error: &serenity::Error) -> Option<isize> {
    match error {
        serenity::Error::Http(HttpError::UnsuccessfulRequest(response)) => {
            Some(response.error.code)
        }
        _ => None,
    }
}

pub(crate) fn is_permission_failure(error: &serenity::Error) -> bool {
    error_code(error) == Some(discord_error::MISSING_PERMISSIONS)
}

/// Whether Discord answered with a 4xx status. That is a refusal, so the request was not applied. A timeout
/// or a network failure says nothing either way, and is not a refusal.
pub(crate) fn is_refusal(error: &serenity::Error) -> bool {
    matches!(
        error,
        serenity::Error::Http(HttpError::UnsuccessfulRequest(response))
            if response.status_code.is_client_error()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_that_does_not_answer_in_time_is_an_error() {
        let answer = timed(
            Duration::from_millis(10),
            std::future::pending::<serenity::Result<()>>(),
        )
        .await;
        assert!(answer.unwrap_err().to_string().contains("in time"));
    }

    #[tokio::test]
    async fn an_answer_in_time_is_passed_through() {
        let answer = timed(Duration::from_secs(5), async {
            Ok::<_, serenity::Error>(7)
        })
        .await;
        assert_eq!(answer.unwrap(), 7);
    }

    #[test]
    fn an_error_that_did_not_come_from_discord_has_no_code() {
        let error = serenity::Error::Other("not from discord");
        assert_eq!(error_code(&error), None);
        assert!(!is_permission_failure(&error));
    }
}
