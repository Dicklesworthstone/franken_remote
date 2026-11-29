//! Sample original operations without cancelling, recreating or independently
//! flushing them. The timer measures pending work; it grants no extra time.
use super::*;
use fr_media::pacing::Availability;

pub(super) fn interval(pacing: &Option<adaptive::CapturePacing>, fixed: u64) -> u64 {
    pacing
        .as_ref()
        .map_or(fixed, adaptive::CapturePacing::interval_us)
}

/// A minimal whole-picture charge avoids capturing into a completely full
/// receiver. This is only an admission hint: the actual AU reserves its exact
/// charge in admit_update. Requiring a maximal AU here would turn four small
/// picture slots into stop-and-wait operation.
pub(super) fn receiver_room(session: &Session) -> io::Result<bool> {
    let state = session.state.lock().map_err(|_| failed())?;
    has_room(&state.credit)
}

fn has_room(credit: &ReceiverCreditWindow) -> io::Result<bool> {
    Ok(credit.can_send(browser::frame_charge(1).map_err(|_| failed())?))
}

pub(super) async fn run<T>(
    session: &Session,
    pacing: &mut Option<adaptive::CapturePacing>,
    sending: bool,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    let Some(pacing) = pacing else {
        return operation.await;
    };
    run_guarded(
        pacing,
        sending,
        operation,
        |task| session.poll_check(task, 1),
        || session.check(),
        || receiver_room(session),
    )
    .await
}

/// The same operation stays pinned across timer turns and is polled only after
/// its original guard. The closures supply the real session/credit owner above;
/// component tests can drive these boundaries without manufacturing a lease.
async fn run_guarded<T>(
    pacing: &mut adaptive::CapturePacing,
    sending: bool,
    operation: impl Future<Output = io::Result<T>>,
    mut guard: impl FnMut(&mut Context<'_>) -> io::Result<u64>,
    mut clock: impl FnMut() -> io::Result<u64>,
    mut room: impl FnMut() -> io::Result<bool>,
) -> io::Result<T> {
    let mut operation = pin!(operation);
    loop {
        let now = clock()?;
        let wake = now.checked_add(5_000).ok_or_else(expired)?;
        let mut timer = pin!(sleep_until(Time::from_nanos(
            wake.checked_mul(1000).ok_or_else(expired)?
        )));
        let result = poll_fn(|task| {
            guard(task)?;
            if let Poll::Ready(result) = operation.as_mut().poll(task) {
                if sending && result.is_ok() {
                    // Local API completion is not delivered bytes or fresh
                    // presentation; shared policy treats this only as enqueue.
                    pacing.note_send(clock()?, Availability::Ready)?;
                }
                return Poll::Ready(result.map(Some));
            }
            // A native/API poll can itself take time. Its original operation
            // and deadline survive, but a pre-poll timestamp cannot describe
            // how much work or send pressure exists after it returns Pending.
            let now = clock()?;
            if sending {
                pacing.note_send(now, Availability::Blocked)?;
            }
            let credit = if room()? {
                Availability::Ready
            } else {
                Availability::Blocked
            };
            pacing.sample(now, credit)?;
            if timer.as_mut().poll(task).is_ready() {
                Poll::Ready(Ok(None))
            } else {
                Poll::Pending
            }
        })
        .await?;
        if let Some(value) = result {
            return Ok(value);
        }
    }
}

#[cfg(test)]
mod tests;
