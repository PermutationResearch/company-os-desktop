//! Await renewable authority without outliving its signed expiry or caller.
use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RenewalStopped {
    Cancelled,
    Expired,
    Refused(String),
}

pub(crate) async fn wait_for_renewal(
    renewal: impl Future<Output = Result<(), String>>,
    remaining: Duration,
    interrupt: &CancellationToken,
) -> Result<(), RenewalStopped> {
    if interrupt.is_cancelled() {
        return Err(RenewalStopped::Cancelled);
    }
    if remaining.is_zero() {
        return Err(RenewalStopped::Expired);
    }
    tokio::select! {
        biased;
        _ = interrupt.cancelled() => Err(RenewalStopped::Cancelled),
        result = tokio::time::timeout(remaining, renewal) => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(RenewalStopped::Refused(error)),
            Err(_) => Err(RenewalStopped::Expired),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expired_authority_refuses_even_an_immediately_ready_renewal() {
        assert_eq!(
            wait_for_renewal(async { Ok(()) }, Duration::ZERO, &CancellationToken::new()).await,
            Err(RenewalStopped::Expired)
        );
    }

    #[tokio::test]
    async fn waiting_for_authority_stops_at_its_expiry() {
        let result = tokio::time::timeout(
            Duration::from_millis(200),
            wait_for_renewal(
                std::future::pending(),
                Duration::from_millis(20),
                &CancellationToken::new(),
            ),
        )
        .await
        .expect("the expiry must bound a hung external renewal");
        assert_eq!(result, Err(RenewalStopped::Expired));
    }

    #[tokio::test]
    async fn cancelled_authority_wait_cannot_start_the_next_turn() {
        let interrupt = CancellationToken::new();
        interrupt.cancel();
        let result = wait_for_renewal(async { Ok(()) }, Duration::from_secs(120), &interrupt).await;
        assert_eq!(result, Err(RenewalStopped::Cancelled));
    }

    #[tokio::test]
    async fn renewed_authority_or_actual_refusal_keeps_its_outcome() {
        let interrupt = CancellationToken::new();
        assert_eq!(
            wait_for_renewal(async { Ok(()) }, Duration::from_secs(120), &interrupt).await,
            Ok(())
        );
        assert_eq!(
            wait_for_renewal(
                async { Err("device revoked".into()) },
                Duration::from_secs(120),
                &interrupt
            )
            .await,
            Err(RenewalStopped::Refused("device revoked".into()))
        );
    }
}
