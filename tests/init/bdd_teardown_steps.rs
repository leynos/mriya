//! Teardown and rollback assertions for the init scenarios.

use rstest_bdd_macros::then;

use super::{
    bdd_steps::{StepError, assert_counter_condition},
    doubles_support::LifecycleEvent,
    test_helpers::{InitContext, InitContextResult},
};

/// Volume ID the scripted backend returns from `create_volume`.
const CREATED_VOLUME_ID: &str = "vol-123";

/// Reports whether teardown ran, targeted the created cache and completed.
fn teardown_targeted_the_created_cache(init_context: &InitContext) -> bool {
    init_context.backend.teardown_calls() > 0
        && init_context.backend.teardown_volume_id().as_deref() == Some(CREATED_VOLUME_ID)
        && init_context
            .backend
            .events()
            .contains(&LifecycleEvent::TeardownCompleted)
}

#[then("the formatter is torn down")]
fn formatter_torn_down(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let events = init_context.backend.events();
    if teardown_targeted_the_created_cache(init_context) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "the ordered teardown should complete against the created cache; \
             calls: {}, cache: {:?}, events: {events:?}",
            init_context.backend.teardown_calls(),
            init_context.backend.teardown_volume_id()
        )))
    }
}

#[then("the new volume is waited for before attachment")]
fn new_volume_waited_for(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let events = init_context.backend.events();
    let ready = events
        .iter()
        .position(|event| *event == LifecycleEvent::VolumeReady);
    let created = events
        .iter()
        .position(|event| *event == LifecycleEvent::InstanceCreated);
    match (ready, created) {
        (Some(ready_index), Some(created_index)) if ready_index < created_index => Ok(()),
        (None, _) => Err(StepError::Assertion(String::from(
            "the new volume was never polled until available",
        ))),
        (_, None) => Err(StepError::Assertion(String::from(
            "the formatter instance was never created",
        ))),
        _ => Err(StepError::Assertion(format!(
            "the volume must reach available before attachment; events: {events:?}"
        ))),
    }
}

#[then("the owned volume is deleted")]
fn owned_volume_deleted(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let events = init_context.backend.events();
    if events.contains(&LifecycleEvent::VolumeDeleted) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "rollback should delete the volume this run created; events: {events:?}"
        )))
    }
}

#[then("no volume is deleted")]
fn no_volume_deleted(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.backend.delete_volume_calls(),
        |count| count == 0,
        "a pre-existing volume must never be deleted",
    )
}
