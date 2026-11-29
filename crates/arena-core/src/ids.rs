use serde::{Deserialize, Serialize};
use ulid::Ulid;

macro_rules! ulid_ids {
    ($($name:ident),+) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(Ulid);

        impl $name {
            pub fn generate() -> Self {
                Self(Ulid::generate())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = ulid::DecodeError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Ulid::from_string(text).map(Self)
            }
        }
    )+};
}

ulid_ids!(RunId, AgentId, TaskId, ApprovalId, MessageId);

macro_rules! hash_ids {
    ($($(#[$doc:meta])* $name:ident),+) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(blake3::Hash);

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.0.to_hex().as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let hex = String::deserialize(deserializer)?;
                blake3::Hash::from_hex(&hex)
                    .map(Self)
                    .map_err(serde::de::Error::custom)
            }
        }
    )+};
}

hash_ids!(
    /// Content address of an artifact: the blake3 hash of its bytes.
    ArtifactId,
    /// What an approval is bound to: one action in one run.
    ActionHash
);

impl ArtifactId {
    pub fn of(content: &[u8]) -> Self {
        Self(blake3::hash(content))
    }
}

impl ActionHash {
    /// Domain-separated, so an action hash can never collide with an artifact id.
    pub(crate) fn derive(canonical: &[u8]) -> Self {
        let mut hasher = blake3::Hasher::new_derive_key("agent-arena 2026-11 gated action v1");
        hasher.update(canonical);
        Self(hasher.finalize())
    }
}
