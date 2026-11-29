// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! TypeScript types of what the runtime hands to the UI, written from the
//! Rust types themselves so the two cannot drift apart.
//!
//! The files live with the UI (`ui/src/lib/messenger/generated/`). A test
//! compares them with what the types say now and fails when one is stale;
//! `make msg-types` (or `UPDATE_TS_BINDINGS=1 cargo test -p
//! messenger-runtime bindings`) writes them again.

use crate::avatars::AvatarPreview;
use crate::calls::{
    CallDirection, CallEnded, CallIncoming, CallLimits, CallLogEntry, CallLogKind, CallMedia, CallNodeInput, CallNodeView, CallOutcome, CallPhase, CallState,
    CallStats, CallVia, CallView, CameraInfo, GroupCallAnnounced, GroupCallEnded, GroupCallLevel, GroupCallPhase,
    GroupCallState, GroupCallView, GroupParticipant, ReconnectReason, RelayPolicy, ScreenInfo, VideoInput, VideoQuality,
    VideoSize, VideoTrack,
};
use crate::call_nodes::{CallNodeClass, CallNodeHealth, CallNodeInfo, CallNodeSource, CallNodesView, CallTrust};
use crate::cards::{ContactPrivateView, OwnPrivateView};
use crate::links::{GroupMembership, LinkGroupKind, LinkView, PrivateServerView, ServerAccess, ServerPreview};
use crate::moderation::{
    BlockedView, DmSettings, GroupModSettings, InvitePreset, InviteStatus, InviteView, LogEntry, LogPage, ModAction, QueueFilter,
    QueueItem, QueuePage, RequestAction, RequestView, RequestsPage, Schedule,
};
use crate::bug::{BugInput, BugResult, BugStatus};
use crate::net::{
    BridgeCheck, BridgeView, CallNodeCheck, CanaryCheck, DiagnosisServers, DirectCheck, HostKind, NetCheck, NetDiagnosis, NetMode, NetStatus, Verdict,
};
use crate::report::{ReportContext, ReportInput, ReportReason, ReportResult, ReportStatus, ReportSubReason, ReportTarget};
use crate::dm_history::DmHistoryPage;
use crate::search::{ChatHit, ChatSearchResult, SearchCursor, SearchPage};
use crate::shared::{SharedCounts, SharedSection};
use messenger_avatar::CropRect;
use messenger_media::{Progress, TransferStage, TransferView};
use messenger_contacts::{BotCommand, CardView, ProfileInput, ProfileView, SocialLink, SocialPlatform, SocialView};
use messenger_dm::BotCard;
use messenger_preview::Preview;
use messenger_richtext::md::{MdBlock, MdInline, MdItem, MdStyle};
use messenger_richtext::{Color, Span, Style};
use ts_rs::{Config, TS};

/// Relative to this crate.
pub const LINKS_FILE: &str = "../../../ui/src/lib/messenger/generated/links.ts";
pub const SHARED_FILE: &str = "../../../ui/src/lib/messenger/generated/shared.ts";
pub const NET_FILE: &str = "../../../ui/src/lib/messenger/generated/net.ts";
pub const PROFILE_FILE: &str = "../../../ui/src/lib/messenger/generated/profile.ts";
pub const TRANSFER_FILE: &str = "../../../ui/src/lib/messenger/generated/transfer.ts";
pub const CALLS_FILE: &str = "../../../ui/src/lib/messenger/generated/calls.ts";
pub const BOT_FILE: &str = "../../../ui/src/lib/messenger/generated/bot.ts";
pub const MODERATION_FILE: &str = "../../../ui/src/lib/messenger/generated/moderation.ts";
pub const MARKDOWN_FILE: &str = "../../../ui/src/lib/messenger/generated/markdown.ts";
pub const SEARCH_FILE: &str = "../../../ui/src/lib/messenger/generated/search.ts";
pub const BUG_FILE: &str = "../../../ui/src/lib/messenger/generated/bug.ts";

const HEADER: &str = "// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Generated from Rust (messenger-runtime/src/bindings.rs). Do not edit:
// run `make msg-types` after changing the Rust types.
";

fn export<T: TS>(cfg: &Config, doc: &str) -> String {
    format!("\n/** {doc} */\nexport {}\n", T::decl(cfg))
}

/// The whole file, as the types say it should be.
pub fn links_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<GroupMembership>(&cfg, "What I am to a group, as far as this device knows.");
    out += &export::<LinkGroupKind>(&cfg, "Whether a group lets anyone in by its link.");
    out += &export::<ServerAccess>(&cfg, "Who may use a server: anyone, its members alone (an invite lets one in), or anyone reads and its authors write.");
    out += &export::<ServerPreview>(&cfg, "A server as its card shows it, before it is added: what it has, whether it is Veydan's, whether it is mine already.");
    out += &export::<LinkView>(&cfg, "What a link inside leads to, as the runtime sees it. The UI never takes a link apart itself.");
    out += &export::<PrivateServerView>(&cfg, "A private server of mine as the settings list it; never its app key.");
    out += &export::<Preview>(&cfg, "What a page outside says about itself.");
    out
}

/// What a chat has shared, as the panel about a chat reads it; and what
/// «load earlier» of a direct chat found of its past.
pub fn shared_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<SharedSection>(&cfg, "A section of what a chat has shared: pictures and videos, files, links, voice and round videos.");
    out += &export::<SharedCounts>(&cfg, "How many messages each section holds. Links are counted by message.");
    out += &export::<DmHistoryPage>(&cfg, "What «load earlier» of a direct chat came to: messages older than the one asked before are there to read (`older`), or the server has nothing older (`end`).");
    out
}

/// Which way the project's servers are reached, as the network panel reads
/// it, and the diagnosis of the network a report of a bug attaches.
pub fn net_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += "\nimport type { CallNodeClass } from './calls';\n";
    out += &export::<NetMode>(&cfg, "Whether the project's servers are reached through a bridge: never, always, or when the direct way fails.");
    out += &export::<BridgeView>(&cfg, "A bridge the user added.");
    out += &export::<NetStatus>(&cfg, "The way to the project's servers as it is now.");
    out += &export::<Verdict>(&cfg, "What trying both ways found.");
    out += &export::<NetCheck>(&cfg, "A check of the direct way and of a bridge.");
    out += &export::<DiagnosisServers>(&cfg, "Which servers the user chose: the project's (the diagnosis is made), their own or none yet (nothing is asked, the lists are empty).");
    out += &export::<HostKind>(&cfg, "What a host of the project is to the manifest: a relay, a media server, a push server, a registry of bridges, a source of the manifest.");
    out += &export::<DirectCheck>(&cfg, "One host of the project asked the direct way, never through a bridge: any HTTP answer is `ok`; `error` is one word: `timeout`, `dns`, `tls`, `refused`, `reset` or `other`.");
    out += &export::<CanaryCheck>(&cfg, "The push of `bytes` (256 KB) to a registry, the direct way: past the size at which a throttled way stalls.");
    out += &export::<BridgeCheck>(&cfg, "One bridge tried on its own (a client that knows it alone): a connection and the probe of `bytes` each way; `error` as in `DirectCheck`.");
    out += &export::<CallNodeCheck>(&cfg, "One call node of the project or of a volunteer that a call may use now: HELLO and one STUN binding, each timed on its own.");
    out += &export::<NetDiagnosis>(&cfg, "The diagnosis of the network, as `messenger_net_diagnose` answers (at most 45 s; what did not finish is `ok: false`, `error: \"timeout\"`). Only the hosts of the project, the addresses of bridges and call nodes and timings: no key, no address of this device, nothing of the user's own servers or chats. With the user's own servers, or none chosen, nothing is asked and the lists are empty.");
    out
}

/// A report of a bug to the project, as the form of a report reads it.
pub fn bug_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += "\nimport type { NetDiagnosis } from './net';\n";
    out += &export::<BugInput>(&cfg, "A report of a bug to the project, as `messenger_bug_send` takes it: `text` 1 to 8000 characters once trimmed; `product` 1 to 32 of `a-z0-9-`; `version` at most 32, `os` 64, `locale` 16 characters; `modules` at most 16 lines of 200; `net` the diagnosis of `messenger_net_diagnose`, when attached (cut, then left out, past 64 KiB of the whole; the text never). Refusals: `bug_text`, `bug_field`, `payload_too_large`, `rate_limited` (more than three a minute), `no_host` (the user's own servers: nothing goes to the project), or the word of the server.");
    out += &export::<BugStatus>(&cfg, "`sent`: the server took it; `queued`: kept on this device and sent when the way is open again (the event `bug.report` tells of it then).");
    out += &export::<BugResult>(&cfg, "What `messenger_bug_send` answers: `id` is the server's (12 hex) when it was sent now.");
    out
}

/// A profile, its bio and links, a contact card, the avatar's crop and the
/// phones, as the profile editor and the cards read them.
pub fn profile_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<Color>(&cfg, "A color of the bio's palette; the UI maps each to a token readable in both themes.");
    out += &export::<Style>(&cfg, "How a piece of a bio is written.");
    out += &export::<Span>(&cfg, "A piece of a bio: text, a link (its text is its address) or a line break.");
    out += &export::<SocialLink>(&cfg, "A link to a profile elsewhere as it is stored and sent: a platform id and a handle.");
    out += &export::<SocialView>(&cfg, "A checked link to a profile elsewhere, as the UI shows it; `url` may be empty.");
    out += &export::<SocialPlatform>(&cfg, "A platform the user can pick for a link.");
    out += &export::<BotCommand>(&cfg, "A command a bot says it answers: `/name` and a line about it, for the «/» menu of a chat with it.");
    out += &export::<ProfileView>(&cfg, "A profile as the UI sees it.");
    out += &export::<ProfileInput>(&cfg, "What the user edits of their own profile; the avatar has commands of its own.");
    out += &export::<CardView>(&cfg, "A contact card as the UI shows it.");
    out += &export::<CropRect>(&cfg, "The part of a picked picture to keep, as fractions 0..1 of its preview.");
    out += &export::<AvatarPreview>(&cfg, "A picked picture, ready to be cropped.");
    out += &export::<OwnPrivateView>(&cfg, "My phone, which never goes into my public profile, and whether my card carries it by default.");
    out += &export::<ContactPrivateView>(&cfg, "The phone a contact sent me in its own card; `null` when none.");
    out
}

/// A message written in Markdown, as the bubble renders it.
pub fn markdown_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<MdStyle>(&cfg, "How a piece of a line is written.");
    out += &export::<MdInline>(&cfg, "A piece of a line: text, code, a link (its host shown beside its words; none for `veydan://`) or a line break.");
    out += &export::<MdBlock>(&cfg, "A block of a Markdown message, as the runtime parsed it; rendered as elements and text nodes, never as HTML.");
    out += &export::<MdItem>(&cfg, "An item of a list: done or not in a task list, and its blocks.");
    out
}

/// A transfer of a file, as the bubbles and the list of transfers read it.
pub fn transfer_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<TransferStage>(&cfg, "Where a transfer is: queued, preparing (a photo is made smaller), checking what an earlier attempt kept, uploading, publishing its message, downloading, assembling, verifying.");
    out += &export::<Progress>(&cfg, "The payload of the runtime event `transfer.progress` (`messenger://event`).");
    out += &export::<TransferView>(&cfg, "A transfer as `messenger_media_transfers` and `messenger_media_transfer` read it.");
    out
}

/// A call, as the call screen, the incoming-call screen and the settings
/// of calls read it.
pub fn calls_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<CallMedia>(&cfg, "What a call carries.");
    out += &export::<CallDirection>(&cfg, "Who called whom.");
    out += &export::<CallPhase>(&cfg, "Where a call is: ringing on their side, ringing here, ICE looking for a way, talking, restoring a lost way while talking, over.");
    out += &export::<ReconnectReason>(&cfg, "Why a call is `reconnecting`: the way went, my network changed, or the peer lost the way.");
    out += &export::<CallVia>(&cfg, "How the media goes: directly between the two, or through a relay.");
    out += &export::<CallOutcome>(&cfg, "How a call ended; `answered_elsewhere` means another device of mine took it.");
    out += &export::<RelayPolicy>(&cfg, "Which way a call may take: `auto` (directly when it works), `relay_only` (my address stays behind a relay).");
    out += &export::<CallLimits>(&cfg, "What the nearest node allows, as it said.");
    out += &export::<VideoTrack>(&cfg, "Which video of a call: mine as the camera sees it, or the peer's.");
    out += &export::<VideoInput>(&cfg, "What I send as video, as `messenger_call_set_video` takes it: nothing, a camera (by id, or the default; `front`/`back` on a phone), a screen or window (by id, or the first screen; a computer only).");
    out += &export::<VideoQuality>(&cfg, "How big my video is sent, for the next time it goes on: 640×360 or 1280×720 at 30 fps.");
    out += &export::<VideoSize>(&cfg, "The size of the frames of one video as they show.");
    out += &export::<CameraInfo>(&cfg, "A camera the engine can open, as `messenger_call_list_cameras` lists them; `id` is what `VideoInput` and `messenger_call_switch_camera` take.");
    out += &export::<ScreenInfo>(&cfg, "A screen or a window that can be shared, as `messenger_call_list_screens` lists them.");
    out += &export::<CallView>(&cfg, "The call as the screen shows it: the `call` of every `call.*` event and the answer of the call commands.");
    out += &export::<CallIncoming>(&cfg, "The payload of the runtime event `call.incoming`; `busy_with_group` says I sit in the room of a group call as it rings: its `accept` is refused, the screen shows \"busy\" instead of \"answer\".");
    out += &export::<CallEnded>(&cfg, "The payload of the runtime event `call.ended`.");
    out += &export::<CallStats>(&cfg, "The `stats` of the runtime event `call.stats`, as the engine tells them.");
    out += &export::<CallNodeView>(&cfg, "A call node the client may use, as the settings list it.");
    out += &export::<CallNodeInput>(&cfg, "One own node, as `messenger_call_set_nodes` takes it.");
    out += &export::<CallState>(&cfg, "The call under way, the policy and the nodes, as `messenger_call_get_state` answers.");
    out += &export::<CallTrust>(&cfg, "Which nodes calls may use: any (mine, the project's, volunteers'), the project's and mine, mine only.");
    out += &export::<CallNodeClass>(&cfg, "Whose a call node is: mine, a group's, the cloud of a subscription, the project's, a volunteer's.");
    out += &export::<CallNodeSource>(&cfg, "Where a call node of the list came from: an invitation of this device, my own list, the cloud, the manifest, the registry.");
    out += &export::<CallNodeHealth>(&cfg, "How a call node is, as far as this device knows: working, at its limits, not letting me in, not reached by the last probe, never asked.");
    out += &export::<CallNodeInfo>(&cfg, "One call node of the settings: whose, from where, how near and how full, whether a call may use it now.");
    out += &export::<CallNodesView>(&cfg, "The call nodes and the trust level, as the `messenger_call_nodes_*` commands answer.");
    out += &export::<GroupCallPhase>(&cfg, "Where I am with the room of a group call: making it, joining it, in it, restoring the way to the node, out of it.");
    out += &export::<GroupParticipant>(&cfg, "One seat of the room of a group call; only a verified seat is a person and is heard. `video_mid` is what `messenger_group_call_video_subscribe` takes; `camera`, `mic`, `screen` are the seat's own word of state, absent when not known (a client of 5.1.11 and before).");
    out += &export::<GroupCallView>(&cfg, "The room of a group call I am in: the `call` of `group_call.state` and the answer of the group call commands.");
    out += &export::<GroupCallAnnounced>(&cfg, "A call announced in a group, for the banner of its chat: the `call` of `group_call.started` and `group_call.ended`.");
    out += &export::<GroupCallEnded>(&cfg, "The payload of the runtime event `group_call.ended`.");
    out += &export::<GroupCallLevel>(&cfg, "The payload of the runtime event `group_call.level`: how loud one seat is.");
    out += &export::<GroupCallState>(&cfg, "The room I am in and the call announced in a group, as `messenger_group_call_get_state` answers.");
    out += &export::<CallLogKind>(&cfg, "Whose call a line of the journal is: between two, or of a group.");
    out += &export::<CallLogEntry>(&cfg, "A call of the journal (the section «Звонки»), over, as `messenger_call_history` lists them, newest first.");
    out
}

/// A card of the bot of Veydan Cloud, as the chat with the bot draws it.
pub fn bot_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<BotCard>(&cfg, "A card of the bot of Veydan Cloud: the `bot_card` of a message whose `content_type` is `bot_card`, set only on what the pinned key sealed. The words of a card are the app's own, by `t`; the values are numbers (unix seconds, bytes) or short words without a space, a dot or a slash, `null` when absent or not what they should be. `unknown`: a type this app does not know, drawn without text.");
    out
}

/// The queue of requests, the settings of direct messages, the moderation
/// of groups and the invitations, as the pages of moderation read them
/// (the facade `messenger_runtime::moderation`, the commands
/// `messenger_moderation_*`).
pub fn moderation_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += &export::<RequestView>(&cfg, "One request of a stranger: the chat, who, the one text that shows, when, and how many of their words wait behind it.");
    out += &export::<RequestsPage>(&cfg, "A page of the queue of requests, newest first, as `messenger_moderation_requests` answers; `next_before` is what to pass for the next page, absent on the last.");
    out += &export::<RequestAction>(&cfg, "What `messenger_moderation_request_act` does with a request: let the stranger in, say no, or shut the key.");
    out += &export::<DmSettings>(&cfg, "Whom I take messages from (`anyone` | `contacts`) and how many days a request waits (0: forever), as `messenger_moderation_dm_settings` answers.");
    out += &export::<QueueItem>(&cfg, "A message waiting in the queue of a group, or hidden there.");
    out += &export::<QueuePage>(&cfg, "A page of the queue of a group, as `messenger_moderation_group_queue` answers.");
    out += &export::<QueueFilter>(&cfg, "What of the queue of a group to show; a field left out means any.");
    out += &export::<ModAction>(&cfg, "One act of moderation in a group, as `messenger_moderation_group_mod` takes it; tagged by `t`.");
    out += &export::<LogEntry>(&cfg, "One line of the log of moderation of a group.");
    out += &export::<LogPage>(&cfg, "A page of the log of moderation, as `messenger_moderation_group_log` answers.");
    out += &export::<Schedule>(&cfg, "When members may post: days 1 (Monday) to 7, `from` and `to` as HH:MM in `tz`.");
    out += &export::<GroupModSettings>(&cfg, "The settings of moderation of a group: who may post (`all` | `managers`), when, and whose messages wait for a manager (`off` | `newcomers` | `all`).");
    out += &export::<InvitePreset>(&cfg, "What an invitation is to be, as `messenger_moderation_invite_create` takes it: a link, a code or a QR, for how many, for how long, for whom.");
    out += &export::<InviteView>(&cfg, "An invitation as `messenger_moderation_invite_list` lists them: `link` for a link and a QR (my contact link with the secret on it), none for a code; `used` counts the keys that came in by it.");
    out += &export::<InviteStatus>(&cfg, "The state of the invitations on this device, as `messenger_moderation_invite_status` answers: `paused_until` when somebody guessed too often (the event `dm.invite_paused` tells of it).");
    out += &export::<BlockedView>(&cfg, "Somebody I block, as `messenger_moderation_blocked` lists them: the key, its npub and what the app calls them.");
    out += &export::<ReportContext>(&cfg, "Where the conduct reported happened; tagged by `t`. In a group, on a person, only the messages of the person reported and of the reporter are attached; on the group, those of any member.");
    out += &export::<ReportReason>(&cfg, "What a report is about.");
    out += &export::<ReportSubReason>(&cfg, "The kind of harm to a child, only with `child_harm`.");
    out += &export::<ReportTarget>(&cfg, "Whom a report is on: `person` (the default) or `group`, the whole group of the context, whose owner the journal names as the accused.");
    out += &export::<ReportInput>(&cfg, "A report of a person or of a whole group (`target`) to the moderators of the project, as `messenger_report_send` takes it: `attach` the last ten messages (ending with `message_id`, or the newest; on a group, of any member), `block` the person after it (not in a group). From a group the report carries its name and `message_id`; on a group `accused` is ignored (may be empty). Refusals: `rate_limited` (more than three a minute), `report_*` of a malformed input (`report_target`: a group reported outside of one), or the word of the server.");
    out += &export::<ReportStatus>(&cfg, "`sent`: the server took it; `queued`: kept on this device and sent when the way is open again (the event `moderation.report` tells of it then).");
    out += &export::<ReportResult>(&cfg, "What `messenger_report_send` answers: how many messages went and how many of them are proved to be their authors', and whether the person was blocked.");
    out
}

/// The search of the conversation, as the list of chats and the filter of
/// a chat read it. A message is the UI's `MessengerMessage` (`api.ts`):
/// `MessageView` is no type of ts-rs.
pub fn search_ts() -> String {
    let cfg = Config::new();
    let mut out = String::from(HEADER);
    out += "\nimport type { MessengerMessage } from '../api';\n";
    out += &export::<SearchCursor>(&cfg, "Where a page of `messenger_search_messages` ends: its `next_before`, passed as `before` for the next page.");
    out += &export::<SearchPage>(&cfg, "What the search found in one chat, as `messenger_search_messages` answers: a page, the newest first, and how many match in all; `partial` while the index of this device is still being written.");
    out += &export::<ChatHit>(&cfg, "A chat whose messages hold the words: how many, and the newest of them.");
    out += &export::<ChatSearchResult>(&cfg, "What the search found across the chats, as `messenger_search_chats` answers: the chat with the newest match first.");
    out
}

/// Every generated file and what it should hold.
pub fn files() -> [(&'static str, String); 11] {
    [
        (LINKS_FILE, links_ts()),
        (SHARED_FILE, shared_ts()),
        (NET_FILE, net_ts()),
        (PROFILE_FILE, profile_ts()),
        (TRANSFER_FILE, transfer_ts()),
        (CALLS_FILE, calls_ts()),
        (BOT_FILE, bot_ts()),
        (MODERATION_FILE, moderation_ts()),
        (MARKDOWN_FILE, markdown_ts()),
        (SEARCH_FILE, search_ts()),
        (BUG_FILE, bug_ts()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn bindings_are_current() {
        for (file, want) in files() {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            if std::env::var_os("UPDATE_TS_BINDINGS").is_some() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, &want).unwrap();
                continue;
            }
            let have = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(have == want, "{} is stale: run `make msg-types`", path.display());
        }
    }

    #[test]
    fn every_membership_the_store_writes_has_a_name_in_typescript() {
        use messenger_groups::service::*;
        for word in [
            MEMBERSHIP_JOINED, MEMBERSHIP_JOINING, MEMBERSHIP_REQUESTED, MEMBERSHIP_REJECTED, MEMBERSHIP_STALE,
            MEMBERSHIP_LEFT, MEMBERSHIP_REMOVED, MEMBERSHIP_BANNED, MEMBERSHIP_DISBANDED,
        ] {
            let m = GroupMembership::parse(word).unwrap_or_else(|| panic!("{word} is not known"));
            assert_eq!(serde_json::to_value(m).unwrap(), serde_json::json!(word), "the UI gets the same word");
        }
        assert!(GroupMembership::parse("member").is_none());
    }
}
