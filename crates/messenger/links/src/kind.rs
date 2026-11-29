// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/// What a link leads to. A well-formed link of a type this version does
/// not know is still a link: a newer client wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LinkType {
    Group,
    Contact,
    /// A VLink bridge to the project's servers, written `vlink`. The word
    /// `bridge` is kept for bridges to other networks: this version does
    /// not know `veydan://bridge/…`.
    Bridge,
    /// A private call node and an invitation to it, written `call-node`.
    CallNode,
    /// A request of recovery through the trusted people, written `recover`
    /// (internal/cloud-recovery.md §8.5).
    Recover,
    /// The card of a server, to add it as a private one (`server`,
    /// internal/messenger-wire.md «Ссылка»).
    Server,
    /// A sign-in to the web cabinet of Veydan Cloud (`web`,
    /// services/cloud/spec/cloud-api.md §16.2).
    Web,
    /// The card of a channel of a community, written `channel`
    /// (internal/communities-wire.md §10): parsed here, nothing more.
    Channel,
    Unknown(String),
}

impl LinkType {
    /// `word` is already known to be small latin letters, with a hyphen
    /// between two words at most.
    pub(crate) fn of(word: &str) -> Self {
        match word {
            "group" => Self::Group,
            "contact" => Self::Contact,
            "vlink" => Self::Bridge,
            "call-node" => Self::CallNode,
            "recover" => Self::Recover,
            "server" => Self::Server,
            "web" => Self::Web,
            "channel" => Self::Channel,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Group => "group",
            Self::Contact => "contact",
            Self::Bridge => "vlink",
            Self::CallNode => "call-node",
            Self::Recover => "recover",
            Self::Server => "server",
            Self::Web => "web",
            Self::Channel => "channel",
            Self::Unknown(w) => w,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vlink_bridge_is_written_vlink() {
        assert_eq!(LinkType::of("vlink"), LinkType::Bridge);
        assert_eq!(LinkType::Bridge.as_str(), "vlink");
        // `bridge` is kept for bridges to other networks; nothing was
        // released with it, so it is no alias.
        assert_eq!(LinkType::of("bridge"), LinkType::Unknown("bridge".into()));
    }

    #[test]
    fn a_call_node_is_written_with_a_hyphen() {
        assert_eq!(LinkType::of("call-node"), LinkType::CallNode);
        assert_eq!(LinkType::CallNode.as_str(), "call-node");
        assert_eq!(
            LinkType::of("callnode"),
            LinkType::Unknown("callnode".into())
        );
    }
}
