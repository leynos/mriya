//! Unit tests for the pure expiry-sweep rules and in-memory fake port.

use std::{
    collections::HashMap,
    time::{Duration, UNIX_EPOCH},
};

use rstest::rstest;
use uuid::Uuid;

use super::{
    ExpirySweepScope,
    fake::FakeSweepProvider,
    fresh_support::{ResourceLabel, attachment_disposition, needs_tagging},
    rules::{Candidate, DiscoveryGroups, Family, field_matches, scope_matches},
    sweep_expired_runs,
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::{
        RunIdentity,
        lifecycle::models::{PublicIpModel, ServerModel, VolumeModel},
    },
};

/// Observation time well after the test expiry and grace.
const NOW: u64 = 2_000;

/// An identity that expired at `expires_at` seconds.
fn identity_at(seed: u128, expires_at: u64) -> RunIdentity {
    RunIdentity::with_run_id(
        Uuid::from_u128(seed),
        UNIX_EPOCH + Duration::from_secs(expires_at),
    )
    .expect("test identity is representable")
}

/// A scope covering `proj` and `zone`.
fn scope() -> ExpirySweepScope {
    ExpirySweepScope {
        project_id: String::from("proj"),
        zones: vec![String::from("zone")],
    }
}

#[rstest]
#[case("proj", "zone", true)]
#[case("", "zone", true)]
#[case("proj", "", true)]
#[case("other", "zone", false)]
#[case("proj", "other", false)]
fn scope_matching_accepts_blank_or_matching_fields(
    #[case] project: &str,
    #[case] zone: &str,
    #[case] expected: bool,
) {
    assert_eq!(scope_matches(project, zone, "proj", "zone"), expected);
}

#[test]
fn field_matching_accepts_blank_or_equal() {
    assert!(field_matches("  ", "proj"));
    assert!(field_matches("proj", "proj"));
    assert!(!field_matches("other", "proj"));
}

#[test]
fn discovery_groups_expired_resources_and_blocks_conflicts() {
    let expired = identity_at(1, 100);
    // Same run tag, different expiry deadline: a conflicting identity.
    let conflicting =
        RunIdentity::with_run_id(Uuid::from_u128(1), UNIX_EPOCH + Duration::from_secs(200))
            .expect("test identity is representable");
    let other_run = identity_at(2, 100);
    let active = identity_at(3, 5_000);
    let mut groups = DiscoveryGroups::default();

    for (tags, resource) in [
        (other_run.tags(), "srv-other"),
        (expired.tags(), "srv-1"),
        (active.tags(), "srv-active"),
        (vec![String::from("untagged")], "srv-untagged"),
    ] {
        let outcome = groups.record_expired(
            Candidate {
                zone: "zone",
                tags: &tags,
                family: Family::Servers,
                id: resource,
            },
            NOW,
        );
        assert!(outcome.is_ok(), "{outcome:?}");
    }
    let conflict = groups.record_expired(
        Candidate {
            zone: "zone",
            tags: &conflicting.tags(),
            family: Family::Servers,
            id: "srv-conflict",
        },
        NOW,
    );
    assert!(
        conflict.is_err(),
        "the conflicting expiry must block the run tag"
    );
    let discovered = groups.into_groups();
    assert_eq!(discovered.len(), 1, "{discovered:?}");
    let (key, group) = discovered
        .into_iter()
        .next()
        .expect("the consistent run is grouped");
    assert_eq!(key, (other_run.run_tag().to_owned(), String::from("zone")));
    assert_eq!(group.identity, other_run);
    assert_eq!(group.servers, vec![String::from("srv-other")]);
}

#[test]
fn attachment_disposition_owns_only_matching_tags() {
    let identity = identity_at(4, 100);
    let cache_tags = vec![String::from("cache")];
    assert_eq!(
        attachment_disposition(&identity.tags(), &identity),
        Disposition::Owned
    );
    assert_eq!(
        attachment_disposition(&cache_tags, &identity),
        Disposition::Retained
    );
}

#[rstest]
#[case::untagged("untagged", Ok(true))]
#[case::matching("match", Ok(false))]
#[case::conflicting("conflict", Err(()))]
#[case::malformed("malformed", Err(()))]
fn needs_tagging_decides_from_tags(#[case] case: &str, #[case] expected: Result<bool, ()>) {
    let identity = identity_at(5, 100);
    let tags = match case {
        "match" => identity.tags(),
        "conflict" => identity_at(6, 200).tags(),
        "malformed" => vec![String::from("mriya-run-not-a-uuid")],
        _ => Vec::new(),
    };
    let resource = ResourceRef::instance_volume("vol-1", "zone");
    let result =
        needs_tagging(&resource, ResourceLabel::RootVolume, &tags, &identity).map_err(|_| ());
    assert_eq!(result, expected);
}

#[tokio::test]
async fn an_invalid_scope_reports_a_cause() {
    let provider = FakeSweepProvider::new();
    let report = sweep_expired_runs(
        &provider,
        &ExpirySweepScope {
            project_id: String::from("  "),
            zones: vec![String::from("zone")],
        },
        NOW,
    )
    .await;
    assert_eq!(
        report.causes,
        vec![String::from("production sweep requires a project id")]
    );
    assert!(provider.cleaned().is_empty());
}

#[tokio::test]
async fn a_listing_failure_is_a_cause_and_other_families_continue() {
    let mut provider = FakeSweepProvider::new();
    provider
        .listing_failures
        .insert(String::from("servers"), String::from("403 denied"));
    let identity = identity_at(7, 100);
    provider.ips.push(PublicIpModel {
        id: String::from("ip-1"),
        address: String::from("192.0.2.1"),
        dynamic: true,
        tags: identity.tags(),
        project: String::from("proj"),
        zone: String::from("zone"),
    });
    provider.ip_reads.insert(
        String::from("ip-1"),
        PublicIpModel {
            id: String::from("ip-1"),
            address: String::from("192.0.2.1"),
            dynamic: true,
            tags: identity.tags(),
            project: String::from("proj"),
            zone: String::from("zone"),
        },
    );

    let report = sweep_expired_runs(&provider, &scope(), NOW).await;

    assert!(
        report
            .causes
            .iter()
            .any(|cause| cause.contains("listing servers in zone: 403 denied")),
        "{report:?}"
    );
    assert_eq!(report.swept_runs, vec![identity.run_tag().to_owned()]);
    assert_eq!(
        report.removed,
        vec![ResourceRef::public_ip("ip-1", "zone", true)]
    );
}

#[tokio::test]
async fn fresh_re_reads_use_the_port_without_http() {
    let mut provider = FakeSweepProvider::new();
    let identity = identity_at(8, 100);
    provider.servers.push(ServerModel {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        project: String::from("proj"),
        state: String::from("stopped"),
        tags: identity.tags(),
        allowed_actions: Vec::new(),
        public_ip: None,
        public_ips: Vec::new(),
        volumes: None,
    });
    let root = VolumeModel {
        id: String::from("srv-1-root"),
        volume_type: String::from("l_ssd"),
        zone: String::from("zone"),
        project: String::from("proj"),
        tags: Vec::new(),
        server: None,
    };
    let cache = VolumeModel {
        id: String::from("srv-1-cache"),
        volume_type: String::from("l_ssd"),
        zone: String::from("zone"),
        project: String::from("proj"),
        tags: vec![String::from("cache")],
        server: None,
    };
    let mut attachments = HashMap::new();
    attachments.insert(String::from("0"), root);
    attachments.insert(String::from("1"), cache);
    provider.server_reads.insert(
        String::from("srv-1"),
        (
            ServerModel {
                id: String::from("srv-1"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: identity.tags(),
                allowed_actions: Vec::new(),
                public_ip: None,
                public_ips: Vec::new(),
                volumes: None,
            },
            attachments,
        ),
    );

    let report = sweep_expired_runs(&provider, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert_eq!(report.swept_runs, vec![identity.run_tag().to_owned()]);
    assert_eq!(
        report.removed,
        vec![
            ResourceRef::server("srv-1", "zone"),
            ResourceRef::instance_volume("srv-1-root", "zone"),
        ]
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("srv-1-cache", "zone")]
    );
    assert_eq!(provider.cleaned().len(), 1);
}

#[tokio::test]
async fn a_vanished_fresh_server_is_not_swept() {
    let mut provider = FakeSweepProvider::new();
    let identity = identity_at(9, 100);
    provider.servers.push(ServerModel {
        id: String::from("srv-gone"),
        zone: String::from("zone"),
        project: String::from("proj"),
        state: String::from("stopped"),
        tags: identity.tags(),
        allowed_actions: Vec::new(),
        public_ip: None,
        public_ips: Vec::new(),
        volumes: None,
    });

    let report = sweep_expired_runs(&provider, &scope(), NOW).await;

    assert!(report.swept_runs.is_empty(), "{report:?}");
    assert!(provider.cleaned().is_empty());
}
