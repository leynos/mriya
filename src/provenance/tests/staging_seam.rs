//! Staging through a fake transport proves the domain uses its narrow seam.

use std::cell::RefCell;

use camino::Utf8Path;

use super::{temp_dir, utf8};
use crate::provenance::{GitProbe, ProvenanceError, SourceSyncer, stage_working_tree};

/// A transport that records probes and copies nothing.
struct FakeSyncer {
    /// Number of Git probes observed.
    probes: RefCell<usize>,
}

impl SourceSyncer for FakeSyncer {
    fn probe_git(&self, _source: &Utf8Path) -> GitProbe {
        *self.probes.borrow_mut() += 1;
        GitProbe {
            identity: None,
            unavailable_reason: Some(String::from("fake probe")),
        }
    }

    fn copy_tree(
        &self,
        _source: &Utf8Path,
        _destination: &Utf8Path,
    ) -> Result<(), ProvenanceError> {
        Ok(())
    }
}

#[test]
fn staging_uses_only_the_narrow_source_syncer_seam() {
    let source = temp_dir();
    let syncer = FakeSyncer {
        probes: RefCell::new(0),
    };

    let staged = stage_working_tree(&utf8(&source), &syncer).expect("the fake seam should stage");

    assert_eq!(
        *syncer.probes.borrow(),
        2,
        "one probe before and after the copy"
    );
    assert!(
        staged.identity().tree_digest.starts_with("sha256:"),
        "{:?}",
        staged.identity()
    );
    assert_eq!(
        staged.identity().git_unavailable_reason.as_deref(),
        Some("fake probe")
    );
}
