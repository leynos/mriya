//! Wire types for the leaf values a journal file carries.
//!
//! Each type here owns one part of the on-disk contract: kebab-case variant
//! names, field names and defaults, and the bare-string allocation tag. They
//! convert explicitly to and from the ownership domain types, which carry no
//! serialization attributes.

use serde::{Deserialize, Serialize};

/// Implements both `From` directions between a domain enum and its wire twin.
macro_rules! enum_conversion {
    ($domain:ty => $wire:ty { $($domain_variant:ident <=> $wire_variant:ident),+ $(,)? }) => {
        impl From<$wire> for $domain {
            fn from(value: $wire) -> Self {
                match value {
                    $(<$wire>::$wire_variant => Self::$domain_variant,)+
                }
            }
        }

        impl From<$domain> for $wire {
            fn from(value: $domain) -> Self {
                match value {
                    $(<$domain>::$domain_variant => Self::$wire_variant,)+
                }
            }
        }
    };
}

use crate::ownership::{
    AllocationScope,
    AllocationTag,
    Disposition,
    PendingCreate,
    ResourceKind,
    ResourceRef,
    StorageFamily,
    UnaccountedPublicAddress,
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

enum_conversion!(ResourceKind => JournalResourceKind {
    Server <=> Server,
    InstanceVolume <=> InstanceVolume,
    BlockVolume <=> BlockVolume,
    PublicIp <=> PublicIp,
    Image <=> Image,
    SshKey <=> SshKey,
});

/// On-disk storage API family of a volume.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalStorageFamily {
    /// Volume managed by the Instances API.
    Instance,
    /// Volume managed by the Block Storage API.
    Block,
}

enum_conversion!(StorageFamily => JournalStorageFamily {
    Instance <=> Instance,
    Block <=> Block,
});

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

enum_conversion!(Disposition => JournalDisposition {
    Owned <=> Owned,
    Retained <=> Retained,
    Borrowed <=> Borrowed,
});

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

/// On-disk record of one public address a create response could not account
/// for.
///
/// Identified entries carry the reported identifier; an unidentified entry
/// names an address entry with no usable identifier. The tagged shape keeps
/// the two cases distinct on disk.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum JournalUnaccountedAddress {
    /// A reported address with a usable identifier.
    Identified {
        /// Provider identifier of the address.
        id: String,
    },
    /// A reported address entry without a usable provider identifier.
    Unidentified,
    /// One or more reported addresses whose number could not be established.
    UnknownCount,
}

impl From<UnaccountedPublicAddress> for JournalUnaccountedAddress {
    fn from(address: UnaccountedPublicAddress) -> Self {
        match address {
            UnaccountedPublicAddress::Identified(id) => Self::Identified { id },
            UnaccountedPublicAddress::Unidentified => Self::Unidentified,
            UnaccountedPublicAddress::UnknownCount => Self::UnknownCount,
        }
    }
}

impl From<JournalUnaccountedAddress> for UnaccountedPublicAddress {
    fn from(address: JournalUnaccountedAddress) -> Self {
        match address {
            JournalUnaccountedAddress::Identified { id } => Self::Identified(id),
            JournalUnaccountedAddress::Unidentified => Self::Unidentified,
            JournalUnaccountedAddress::UnknownCount => Self::UnknownCount,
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

enum_conversion!(PendingCreate => JournalPendingCreate {
    Server <=> Server,
    Volume <=> Volume,
});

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
