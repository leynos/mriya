//! Deterministic deadline-boundary tests for paginated reconciliation.
//!
//! Tokio's `Timeout` polls its inner future before its timer, so a listing
//! that becomes ready at or after expiry could be accepted and could start
//! another page. These tests poll the pagination loop one step at a time under
//! a paused clock, making that ordering deterministic.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
    time::Duration,
};

use tokio::{
    sync::oneshot,
    time::{Instant, advance},
};

use crate::scaleway::{
    ScalewayBackendError,
    lifecycle::{
        api::{Operation, collect_pages_before},
        models::VolumeModel,
        volume_types::InstanceVolumeType,
        volumes::deadline::collect_volume_types_before,
    },
};

/// A volume carrying `id` for the volume-type tests.
fn volume(id: &str) -> VolumeModel {
    VolumeModel {
        id: id.to_owned(),
        volume_type: String::from("b_ssd"),
        zone: String::from("zone"),
        project: String::from("proj"),
        tags: Vec::new(),
        server: None,
    }
}

/// Polls `future` once with a no-op waker.
fn poll_once<F: std::future::Future>(future: &mut Pin<Box<F>>) -> Poll<F::Output> {
    future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
}

/// A provider error for a dropped test sender.
fn dropped_sender() -> ScalewayBackendError {
    ScalewayBackendError::Provider {
        message: String::from("test sender dropped"),
    }
}

/// A listing that becomes ready after expiry cannot be accepted.
///
/// The future is polled once to register its receiver, the clock is advanced
/// past the deadline, and only then is the match sent. `timeout_at` would
/// accept the ready match because it polls the inner future first; the loop
/// rejects it because the result is observed after the deadline.
#[tokio::test(start_paused = true)]
async fn a_listing_ready_after_expiry_is_rejected() {
    let deadline = Instant::now() + Duration::from_millis(50);
    let (sender, channel_receiver) = oneshot::channel::<Vec<&'static str>>();
    let mut receivers = VecDeque::from([channel_receiver]);
    let mut future = Box::pin(collect_pages_before(
        Operation("list test"),
        deadline,
        move |_page| {
            let next = receivers.pop_front().expect("one page is fetched");
            async move { next.await.map_err(|_| dropped_sender()) }
        },
    ));

    assert!(poll_once(&mut future).is_pending(), "the first page waits");

    advance(Duration::from_millis(60)).await;
    sender
        .send(vec!["late-match"])
        .expect("the test receiver is alive");
    let result = poll_once(&mut future);

    assert!(
        matches!(result, Poll::Ready(Ok(None))),
        "a match observed after expiry must be unresolved: {result:?}"
    );
}

/// A later page ready after expiry cannot be accepted or start another page.
#[tokio::test(start_paused = true)]
async fn pagination_stops_when_a_later_page_is_ready_after_expiry() {
    let deadline = Instant::now() + Duration::from_millis(50);
    let (first_sender, first_receiver) = oneshot::channel::<Vec<&'static str>>();
    let (second_sender, second_receiver) = oneshot::channel::<Vec<&'static str>>();
    let receivers = RefCell::new(VecDeque::from([first_receiver, second_receiver]));
    let fetches = Rc::new(Cell::new(0_u32));
    let fetch_count = Rc::clone(&fetches);
    let mut future = Box::pin(collect_pages_before(
        Operation("list test"),
        deadline,
        move |_page| {
            fetch_count.set(fetch_count.get() + 1);
            let receiver = receivers
                .borrow_mut()
                .pop_front()
                .expect("at most two pages are fetched");
            async move { receiver.await.map_err(|_| dropped_sender()) }
        },
    ));

    assert!(poll_once(&mut future).is_pending(), "the first page waits");
    first_sender
        .send(vec!["first"])
        .expect("the first receiver is alive");
    assert!(
        poll_once(&mut future).is_pending(),
        "the second page must start before the deadline"
    );

    advance(Duration::from_millis(60)).await;
    second_sender
        .send(vec!["second"])
        .expect("the second receiver is alive");
    let result = poll_once(&mut future);

    assert!(
        matches!(result, Poll::Ready(Ok(None))),
        "a second page ready after expiry must be rejected: {result:?}"
    );
    assert_eq!(
        fetches.get(),
        2,
        "no page after the expired page may be requested"
    );
}

/// Volume-type listing does not start the next type after expiry and rejects
/// a volume match observed after expiry.
#[tokio::test(start_paused = true)]
async fn a_volume_type_transition_and_late_match_respect_the_deadline() {
    let deadline = Instant::now() + Duration::from_millis(50);
    let (local_sender, local_receiver) = oneshot::channel::<Vec<VolumeModel>>();
    let (basic_sender, basic_receiver) = oneshot::channel::<Vec<VolumeModel>>();
    let receivers = RefCell::new(VecDeque::from([local_receiver, basic_receiver]));
    let seen_types = Rc::new(RefCell::new(Vec::new()));
    let types_for_fetch = Rc::clone(&seen_types);
    let mut future = Box::pin(collect_volume_types_before(deadline, move |kind, _page| {
        types_for_fetch.borrow_mut().push(kind);
        let receiver = receivers
            .borrow_mut()
            .pop_front()
            .expect("each volume type fetches once");
        async move { receiver.await.map_err(|_| dropped_sender()) }
    }));

    assert!(
        poll_once(&mut future).is_pending(),
        "the local volume type waits"
    );
    local_sender
        .send(Vec::new())
        .expect("the local receiver is alive");
    assert!(
        poll_once(&mut future).is_pending(),
        "the basic volume type must start before the deadline"
    );
    assert_eq!(
        seen_types.borrow().as_slice(),
        &[InstanceVolumeType::Local, InstanceVolumeType::Basic],
        "the first type completes and the second starts while time remains"
    );

    advance(Duration::from_millis(60)).await;
    basic_sender
        .send(vec![volume("late")])
        .expect("the basic receiver is alive");
    let result = poll_once(&mut future);

    assert!(
        matches!(result, Poll::Ready(Ok(None))),
        "a volume match observed after expiry must be unresolved: {result:?}"
    );
    assert_eq!(
        seen_types.borrow().as_slice(),
        &[InstanceVolumeType::Local, InstanceVolumeType::Basic],
        "no further volume type may start after the deadline"
    );
}

/// An already-expired deadline prevents the first volume-type listing.
#[tokio::test(start_paused = true)]
async fn an_expired_deadline_starts_no_volume_type_listing() {
    let deadline = Instant::now();
    let fetched = Rc::new(Cell::new(false));
    let fetched_by_call = Rc::clone(&fetched);

    let result = collect_volume_types_before(deadline, move |_kind, _page| {
        fetched_by_call.set(true);
        async { Ok(Vec::new()) }
    })
    .await;

    assert!(
        matches!(result, Ok(None)),
        "an expired deadline must return unresolved: {result:?}"
    );
    assert!(
        !fetched.get(),
        "no listing may start once the deadline has passed"
    );
}
