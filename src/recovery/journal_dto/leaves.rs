//! Wire types for the leaf values a journal file carries.
//!
//! Each type here owns one part of the on-disk contract: kebab-case variant
//! names, field names and defaults, and the bare-string allocation tag. They
//! convert explicitly to and from the ownership domain types, which carry no
//! serialization attributes.

use serde::{Deserialize, Serialize};

use crate::ownership::{
    AllocationScope,
    AllocationTag,
    Disposition,
    PendingCreate,
    ResourceKind,
    ResourceRef,
    StorageFamily,
};

/// On-disk kind of a recorded resource.
///
/// Kept separate from [`ResourceKind`] so the kebab-case wire names are this
/// module's contract rather than a domain attribute.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalResourceKind {
    /// A compute server (instance).
    Server,
    /// A volume managed through the Instances API.
    InstanceVolume,
    /// A volume managed through the Block Storage API.
    BlockVolume,
    /// A public IP address allocation.
    PublicIp,
    /// A provider image used as a boot source.
    Image,
    /// An SSH key registered with the provider.
    SshKey,
}

impl From<JournalResourceKind> for ResourceKind {
    fn from(kind: JournalResourceKind) -> Self {
        match kind {
            JournalResourceKind::Server => Self::Server,
            JournalResourceKind::InstanceVolume => Self::InstanceVolume,
            JournalResourceKind::BlockVolume => Self::BlockVolume,
            JournalResourceKind::PublicIp => Self::PublicIp,
            JournalResourceKind::Image => Self::Image,
            JournalResourceKind::SshKey => Self::SshKey,
        }
    }
}

impl From<ResourceKind> for JournalResourceKind {
    fn from(kind: ResourceKind) -> Self {
        match kind {
            ResourceKind::Server => Self::Server,
            ResourceKind::InstanceVolume => Self::InstanceVolume,
            ResourceKind::BlockVolume => Self::BlockVolume,
            ResourceKind::PublicIp => Self::PublicIp,
            ResourceKind::Image => Self::Image,
            ResourceKind::SshKey => Self::SshKey,
        }
    }
}

/// On-disk storage API family of a volume.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalStorageFamily {
    /// Volume managed by the Instances API.
    Instance,
    /// Volume managed by the Block Storage API.
    Block,
}

impl From<JournalStorageFamily> for StorageFamily {
    fn from(family: JournalStorageFamily) -> Self {
        match family {
            JournalStorageFamily::Instance => Self::Instance,
            JournalStorageFamily::Block => Self::Block,
        }
    }
}

impl From<StorageFamily> for JournalStorageFamily {
    fn from(family: StorageFamily) -> Self {
        match family {
            StorageFamily::Instance => Self::Instance,
            StorageFamily::Block => Self::Block,
        }
    }
}

/// On-disk ownership disposition of a recorded resource.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalDisposition {
    /// Allocated by this run; cleanup deletes it.
    Owned,
    /// Deliberately kept after the run; cleanup detaches but never deletes it.
    Retained,
    /// Referenced by this run but owned by someone else; cleanup detaches but
    /// never deletes it.
    Borrowed,
}

impl From<JournalDisposition> for Disposition {
    fn from(disposition: JournalDisposition) -> Self {
        match disposition {
            JournalDisposition::Owned => Self::Owned,
            JournalDisposition::Retained => Self::Retained,
            JournalDisposition::Borrowed => Self::Borrowed,
        }
    }
}

impl From<Disposition> for JournalDisposition {
    fn from(disposition: Disposition) -> Self {
        match disposition {
            Disposition::Owned => Self::Owned,
            Disposition::Retained => Self::Retained,
            Disposition::Borrowed => Self::Borrowed,
        }
    }
}

/// On-disk zone and project that bound a journal's resources.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalScope {
    /// Availability zone every resource was allocated in.
    pub zone: String,
    /// Project that owns the resources.
    pub project_id: String,
}

impl From<JournalScope> for AllocationScope {
    fn from(scope: JournalScope) -> Self { Self::new(scope.zone, scope.project_id) }
}

impl From<AllocationScope> for JournalScope {
    fn from(scope: AllocationScope) -> Self {
        Self {
            zone: scope.zone,
            project_id: scope.project_id,
        }
    }
}

/// On-disk correlation tag, serialized as a bare string.
///
/// The tag keeps the same prefix and non-empty suffix rule as
/// [`AllocationTag::parse`], so a journal naming an invalid tag is rejected as
/// it always was.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct JournalAllocationTag(AllocationTag);

impl TryFrom<String> for JournalAllocationTag {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        AllocationTag::parse(&value)
            .map(Self)
            .ok_or_else(|| format!("invalid allocation tag: {value}"))
    }
}

impl From<JournalAllocationTag> for String {
    fn from(value: JournalAllocationTag) -> Self { value.0.into() }
}

impl From<JournalAllocationTag> for AllocationTag {
    fn from(value: JournalAllocationTag) -> Self { value.0 }
}

impl From<AllocationTag> for JournalAllocationTag {
    fn from(tag: AllocationTag) -> Self { Self(tag) }
}

/// On-disk create-request marker for in-flight provider creates.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalPendingCreate {
    /// A server create request.
    Server,
    /// A volume create request.
    Volume,
}

impl From<JournalPendingCreate> for PendingCreate {
    fn from(pending: JournalPendingCreate) -> Self {
        match pending {
            JournalPendingCreate::Server => Self::Server,
            JournalPendingCreate::Volume => Self::Volume,
        }
    }
}

impl From<PendingCreate> for JournalPendingCreate {
    fn from(pending: PendingCreate) -> Self {
        match pending {
            PendingCreate::Server => Self::Server,
            PendingCreate::Volume => Self::Volume,
        }
    }
}

/// On-disk reference to one provider resource.
///
/// The field names, optional-field defaults, and omission of absent optionals
/// are the on-disk contract. Absent optionals are skipped rather than written
/// as `null`, matching journals from earlier builds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalResourceRef {
    /// Kind of resource this reference names.
    kind: JournalResourceKind,
    /// Provider identifier.
    id: String,
    /// Availability zone that holds the resource.
    zone: String,
    /// Storage API family for volume references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_family: Option<JournalStorageFamily>,
    /// Whether a public IP is dynamic, for references that name an IP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ip_dynamic: Option<bool>,
}

impl From<ResourceRef> for JournalResourceRef {
    fn from(reference: ResourceRef) -> Self {
        Self {
            kind: reference.kind().into(),
            id: reference.id().to_owned(),
            zone: reference.zone().to_owned(),
            storage_family: reference.storage_family().map(JournalStorageFamily::from),
            ip_dynamic: reference.ip_dynamic(),
        }
    }
}

impl From<JournalResourceRef> for ResourceRef {
    fn from(reference: JournalResourceRef) -> Self {
        let mut domain = Self::new(reference.kind.into(), reference.id, reference.zone);
        if let Some(family) = reference.storage_family {
            domain = domain.with_storage_family(family.into());
        }
        if let Some(is_dynamic) = reference.ip_dynamic {
            domain = domain.with_ip_dynamic(is_dynamic);
        }
        domain
    }
}
