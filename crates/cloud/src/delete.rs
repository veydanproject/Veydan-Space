// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Deleting the account (vcloud-plan.md 4.6, cloud-api.md 4.4): the word
//! DELETE and the lock on the screen, `DELETE /cloud/v1/account?confirm=
//! DELETE` signed by the identity, then this device unbinds — the box
//! `cloud` erased — and shows the receipt. Another device of the same
//! identity unbinds on the card `account.deleted` of the vcloud bot.

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use veydan_shell::seams::{self, BotCards, Card, CloudError, LockBox, LockConfirm, SeamFuture};
use zeroize::Zeroizing;

use crate::account;
use crate::activate::Activation;
use crate::api::{CloudApi, Deleted};

/// The event a device sends its screens when its account is gone, with a
/// [`DeleteReceipt`]: the sync backend `cloud` and the pages let go of it.
pub const EVENT_DELETED: &str = "cloud://account-deleted";

/// The word the screen asks for, and the query of the request carries.
pub const CONFIRM_WORD: &str = "DELETE";

/// The card of the bot that tells the other devices (cloud-recovery.md §10).
pub const CARD_DELETED: &str = "account.deleted";

/// A local refusal of the module: a lock is set and the secret given is
/// not its own.
pub const LOCK_WRONG: &str = "lock_wrong";

/// The check of the lock before a dangerous action: the shell's lock in
/// the app ([`seams::lock_confirm`]), a fake one in the tests.
pub trait LockGate: Send + Sync {
    /// What the lock says to `secret`, changing nothing.
    fn confirm<'a>(&'a self, secret: Option<&'a str>) -> SeamFuture<'a, LockConfirm>;
}

/// [`LockGate`] over the lock the shell runs.
struct AppLockGate<R: Runtime>(AppHandle<R>);

impl<R: Runtime> LockGate for AppLockGate<R> {
    fn confirm<'a>(&'a self, secret: Option<&'a str>) -> SeamFuture<'a, LockConfirm> {
        Box::pin(seams::lock_confirm(&self.0, secret))
    }
}

/// The gate offered as a seam (a test's), else the app's lock.
pub(crate) fn lock_gate<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn LockGate> {
    veydan_shell::seam::<dyn LockGate, _, _>(app)
        .unwrap_or_else(|| Arc::new(AppLockGate(app.clone())))
}

/// What the screen shows after the account is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteReceipt {
    pub deleted_at: u64,
    /// The number for the stores: 12 Crockford characters in three groups
    /// of four, 14 with the dashes (`7K2M-ABCD-EFGH`).
    pub receipt: String,
    /// How many trusted people were told to drop their share: none until
    /// the shares exist (Social Recovery, stage C5).
    pub shares_revoked: u32,
    /// Learnt from the card of the bot, not deleted from this device.
    pub from_card: bool,
}

/// Whether the word typed is the confirmation, spaces around it aside.
pub fn confirmed(word: &str) -> bool {
    word.trim() == CONFIRM_WORD
}

/// The keys of the box `cloud` the account leaves behind besides itself:
/// the Recovery Key and its generation, the state of the escrow, a reissue
/// under way, the escrows it retired and the trusted people. A new
/// activation of the same npub starts from nothing (the first issue, not
/// `already_set_up`). The shares this device keeps for others lie in a box
/// of their own (`recovery_shares`) and stay, and so does the highest
/// generation this device used (`KEY_TOP`): vcloud forgets its record with
/// the account, and the next deal of these words still goes above every
/// share out there (cloud-recovery.md §1, round 9 of the review, 4).
pub const RECOVERY_KEYS: [&str; 10] = [
    crate::escrow::KEY_RK,
    crate::escrow::KEY_GENERATION,
    crate::escrow::KEY_ESCROW_STATE,
    crate::escrow::KEY_SHARES,
    crate::reissue::KEY_PENDING,
    crate::reissue::KEY_RETIRED,
    crate::social::KEY_TRUSTEES,
    crate::social::KEY_INTENTS,
    crate::second_wrap::KEY_HOLDER,
    crate::second_wrap::KEY_JUDGED,
];

/// Forgets the account in the box: what recovery kept of it, then the
/// account itself (it works while the lock is closed).
pub async fn erase_box(boxed: &dyn LockBox) -> Result<(), CloudError> {
    for key in RECOVERY_KEYS {
        boxed.delete(key).await?;
    }
    account::erase(boxed).await
}

/// What the box `cloud` keeps of an account besides [`RECOVERY_KEYS`] and
/// the account itself: the highest generation dealt here, the identity
/// found gone, the keys of a vault moved or made anew. A deletion of the
/// account leaves them (the first on purpose, the courses end by
/// themselves); another account takes them all ([`forget_other_account`]).
pub(crate) const ACCOUNT_KEYS: [&str; 5] = [
    crate::escrow::KEY_TOP,
    crate::second_wrap::KEY_GONE,
    crate::recreate::KEY_FROM,
    crate::recreate::KEY_TO,
    crate::anew::KEY_NEW,
];

/// Another account takes this device (platform-spec 9.9, D5; QA
/// 2026-12-10, SW-1): nothing the module keeps of the account before
/// stays to name the next one. The box `cloud` goes whole — the Recovery
/// Key and its generations, the state of its escrow, the trusted people,
/// the keys of a vault moved or made anew, the account of Veydan Cloud
/// ([`RECOVERY_KEYS`], [`ACCOUNT_KEYS`]) —, and so does the box
/// `recovery_shares`: the shares this device keeps for others were given
/// to the account before, not to the next one. What the settings noted
/// of its words, its escrow and its vault goes too
/// ([`crate::vault::forget_account_before`]). Works while the lock is
/// closed, and must come before the lock of that account goes: its
/// release carries both boxes to the key of the account of now. `boxed`
/// is the box `cloud` (the lock's own in the app, a test's seam).
pub async fn forget_other_account(
    db: &sqlx::Pool<sqlx::Sqlite>,
    lock: &veydan_lock::Lock,
    boxed: &dyn LockBox,
) -> Result<(), CloudError> {
    for key in RECOVERY_KEYS.iter().chain(ACCOUNT_KEYS.iter()) {
        boxed.delete(key).await?;
    }
    account::erase(boxed).await?;
    for name in [crate::escrow::BOX, crate::trustee::BOX_SHARES] {
        let kept = lock.secret_box(name);
        for key in kept.names().await.map_err(crate::restore::lock_error)? {
            kept.delete(&key).await.map_err(crate::restore::lock_error)?;
        }
    }
    crate::vault::forget_account_before(db).await;
    Ok(())
}

/// The identity `npub` (hex) took this device by a restore or a link:
/// [`forget_other_account`] when the Recovery Key in the box is another
/// identity's (`second_wrap::holder`). Nothing where the box names no
/// holder or names `npub`. Whether it forgot.
pub(crate) async fn forget_unless_of(
    db: &sqlx::Pool<sqlx::Sqlite>,
    lock: &veydan_lock::Lock,
    boxed: &dyn LockBox,
    npub: &str,
) -> Result<bool, CloudError> {
    match crate::second_wrap::holder(boxed).await? {
        Some(holder) if holder != npub => {
            forget_other_account(db, lock, boxed).await?;
            eprintln!("cloud: the Recovery Key on this device was of another account: it is forgotten with what was kept of that account");
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// [`forget_other_account`] in the app, step 1 of a switch of sync
/// (`CloudCredentials::forget_account`).
pub(crate) async fn forget_for_switch<R: Runtime>(app: &AppHandle<R>) -> Result<(), CloudError> {
    forget_in_app(app, None).await
}

/// [`forget_unless_of`] in the app, once a link took the device for the
/// identity `npub` (hex): a device bound to no vault had no switch to
/// forget the account before.
pub(crate) async fn forget_for_link<R: Runtime>(app: &AppHandle<R>, npub: &str) -> Result<(), CloudError> {
    forget_in_app(app, Some(npub)).await
}

/// Not beside a pass that tells the lock whose its recovery is (a key it
/// read would hold the row again); the activation shown goes with the
/// account.
async fn forget_in_app<R: Runtime>(app: &AppHandle<R>, unless: Option<&str>) -> Result<(), CloudError> {
    let (Some(core), Some(lock)) = (app.try_state::<veydan_core::Core>(), app.try_state::<veydan_lock::Lock>()) else {
        return Ok(());
    };
    let passes = app.try_state::<crate::second_wrap::Passes>();
    let _alone = match &passes {
        Some(passes) => Some(passes.alone().await),
        None => None,
    };
    let boxed = account::boxed(app);
    let forgot = match unless {
        Some(npub) => forget_unless_of(&core.db, lock.inner(), boxed.as_ref(), npub).await?,
        None => {
            forget_other_account(&core.db, lock.inner(), boxed.as_ref()).await?;
            eprintln!("cloud: another account signs on this device: the Recovery Key, the escrow and the account before are forgotten");
            true
        }
    };
    if forgot {
        if let Some(activation) = app.try_state::<Activation>() {
            activation.reset();
        }
        // The alerts of recovery live for the run of the app: those of the
        // account before («your 12 words were read», a request to cancel)
        // must not stay on the screens of the next (QA 2026-12-10 R4).
        let alerts = crate::cancel::alerts_of(app);
        if !alerts.clear().is_empty() {
            crate::cancel::tell(app, &alerts);
        }
    }
    Ok(())
}

/// Deletes the account on the server and forgets it here: the receipt of
/// the server, then `revoke` (the shares revoked, how many), then the box
/// erased ([`erase_box`]). `revoke` runs only once the server deleted the
/// account (merge of 5б, Fable 2.3); a deletion that failed leaves the box
/// and the shares as they were.
pub async fn delete_account(
    api: &dyn CloudApi,
    boxed: &dyn LockBox,
    revoke: impl std::future::Future<Output = u32>,
) -> Result<(Deleted, u32), CloudError> {
    let deleted = api.delete().await?;
    let revoked = revoke.await;
    erase_box(boxed).await?;
    Ok((deleted, revoked))
}

/// This device lets go of the account: nothing kept, no activation shown,
/// and the screens told.
async fn unbind<R: Runtime>(app: &AppHandle<R>, receipt: &DeleteReceipt) {
    let boxed = account::boxed(app);
    // Not beside a pass that tells the lock whose its recovery is
    // (`second_wrap::mark`): the key it read would hold the row again
    // after the release below.
    let passes = app.try_state::<crate::second_wrap::Passes>();
    let _alone = match &passes {
        Some(passes) => Some(passes.alone().await),
        None => None,
    };
    // A course of a re-creation of its vault ends with the account: its
    // storage is gone, and a course left would be driven against whatever
    // the same key activates next (fifteenth review, L2-1).
    if let Some(core) = app.try_state::<veydan_core::Core>() {
        if let Err(e) = crate::recreate::account_left(&core.db, boxed.as_ref()).await {
            eprintln!("cloud: the re-creation of the vault was not ended with the account: {e}");
        }
    }
    let _ = erase_box(boxed.as_ref()).await;
    // The words of the account went with it: the lock is told that
    // nobody holds its recovery (platform-spec 8.1, `recovery_holder`),
    // and issues its own words again where its row has no second wrap —
    // at the next change of its secret, or by the button of its
    // settings. A second wrap in place stays: the words that opened the
    // lock keep opening it.
    if let Some(lock) = app.try_state::<veydan_lock::Lock>() {
        if let Err(e) = lock.recovery_release().await {
            eprintln!("cloud: the lock was not told that the account is gone: {e}");
        }
    }
    // What the vault noted of the words goes with them (twelfth review, 2).
    if let Some(core) = app.try_state::<veydan_core::Core>() {
        crate::vault::forget_shares(&core.db).await;
    }
    // The vault went with the account: the archive of this device goes
    // nowhere from now on, whatever binding is left (the storage no longer
    // opens, and no look tells the messenger anything more). The messenger
    // marks the keys of the groups that lay there (internal/messenger-wire.md
    // §4, «Ключ, лежавший в хранилище под одним nsec»).
    if let Some(pq) = veydan_shell::seam::<dyn seams::PqAccount, R, _>(app) {
        let gone = seams::VaultNote { vault: "unknown".into(), closed: false, exposed: Vec::new(), bound: false, moved_at: 0 };
        if let Err(e) = pq.vault_noted(&gone).await {
            eprintln!("cloud: the messenger was not told that the vault is gone with the account: {e}");
        }
    }
    if let Some(activation) = app.try_state::<Activation>() {
        activation.reset();
    }
    let _ = app.emit(EVENT_DELETED, receipt);
}

/// Deletes the account of Veydan Cloud of this identity: `confirm` must be
/// the word DELETE (else `confirm_required`), `lock_secret` the secret of
/// the lock when one is set (else `lock_wrong`). Then the request, and this
/// device unbinds. With `revoke_shares` (plan 4.6) the trusted people are
/// asked to drop their shares once the account is deleted, best effort:
/// how many were asked is in the receipt.
#[tauri::command]
pub async fn cloud_delete_account<R: Runtime>(
    app: AppHandle<R>,
    confirm: String,
    lock_secret: Option<String>,
    revoke_shares: bool,
) -> Result<DeleteReceipt, CloudError> {
    let lock_secret = lock_secret.map(Zeroizing::new);
    if !confirmed(&confirm) {
        return Err(CloudError::new(
            "confirm_required",
            "type the word DELETE to delete the account",
        ));
    }
    let secret = lock_secret.as_ref().map(|s| s.as_str());
    match lock_gate(&app).confirm(secret).await? {
        LockConfirm::NoLock | LockConfirm::Confirmed => {}
        LockConfirm::Wrong => {
            return Err(CloudError::new(
                LOCK_WRONG,
                "the secret of the lock is not right",
            ))
        }
    }
    // Plan 4.6: the shares are revoked best effort (without the escrow a
    // share is useless anyway) — only once vcloud deleted the account
    // (merge of 5б, Fable 2.3): the trusted people keep a revoke for good,
    // and one sent before a deletion that failed would leave the set of
    // this device unable to heal. The set is read before the box goes.
    let boxed = account::boxed(&app);
    let revoking = if revoke_shares {
        match crate::social::social_of(&app).await {
            Ok(social) => crate::social::load(boxed.as_ref())
                .await
                .ok()
                .flatten()
                .map(|set| (social, set)),
            Err(_) => None,
        }
    } else {
        None
    };
    let revoke = async {
        match &revoking {
            Some((social, set)) => social.revoke_set(set).await,
            None => 0,
        }
    };
    let (deleted, shares_revoked) =
        delete_account(crate::client(&app).as_ref(), boxed.as_ref(), revoke).await?;
    let receipt = DeleteReceipt {
        deleted_at: deleted.deleted_at,
        receipt: deleted.receipt,
        shares_revoked,
        from_card: false,
    };
    unbind(&app, &receipt).await;
    Ok(receipt)
}

/// The receipt a card `account.deleted` carries; `None` for another card.
pub fn receipt_of(card: &Card) -> Option<DeleteReceipt> {
    if card.t != CARD_DELETED {
        return None;
    }
    let receipt = card.fields.get("receipt")?.as_str()?.to_string();
    let at = card
        .fields
        .get("at")
        .and_then(|v| v.as_u64())
        .unwrap_or(card.at);
    Some(DeleteReceipt {
        deleted_at: at,
        receipt,
        shares_revoked: 0,
        from_card: true,
    })
}

/// A card of the bot: `account.deleted` unbinds this device and is
/// dismissed; the others are left to whoever handles them.
pub async fn take_card<R: Runtime>(app: &AppHandle<R>, cards: &dyn BotCards, card: &Card) -> bool {
    let Some(receipt) = receipt_of(card) else {
        return false;
    };
    unbind(app, &receipt).await;
    let _ = cards.dismiss(&card.id).await;
    true
}

/// Listens to the cards of the vcloud bot for the whole run of the app.
pub fn listen_cards<R: Runtime>(app: AppHandle<R>) {
    let Some(cards) = veydan_shell::seam::<dyn BotCards, _, _>(&app) else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let Ok(mut rx) = cards.cards().await else {
            return;
        };
        while let Some(card) = rx.recv().await {
            if !take_card(&app, cards.as_ref(), &card).await {
                // The cards of recovery (§10) are the alerts of cancel.rs.
                crate::cancel::take_card(&app, cards.as_ref(), &card).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, MemoryBox};
    use serde_json::{json, Map};
    use std::sync::Mutex;
    use veydan_shell::seams::code;

    /// What recovery kept of the account, as a device that issued a key,
    /// reissued it and chose trusted people would have it.
    async fn keep_recovery(boxed: &dyn LockBox) {
        for key in RECOVERY_KEYS {
            boxed.put(key, b"kept").await.expect("put");
        }
    }

    /// The keys of recovery still in the box.
    async fn recovery_left(boxed: &dyn LockBox) -> Vec<&'static str> {
        let mut left = Vec::new();
        for key in RECOVERY_KEYS {
            if boxed.get(key).await.expect("get").is_some() {
                left.push(key);
            }
        }
        left
    }

    #[test]
    fn only_the_word_delete_confirms() {
        assert!(confirmed("DELETE") && confirmed("  DELETE\n"));
        for no in ["", "delete", "Delete", "DELETE!", "УДАЛИТЬ"] {
            assert!(!confirmed(no), "{no}");
        }
    }

    /// The request is the contract's, the receipt comes back, the box is
    /// empty after; the same request again answers the same receipt.
    #[tokio::test]
    async fn the_account_is_deleted_and_the_box_erased() {
        let fake = Fake::start(2).await;
        fake.add_account();
        let api = fake.client();
        let boxed = MemoryBox::default();
        crate::account::refresh(&api, &boxed)
            .await
            .expect("refresh");
        assert!(crate::account::read(&boxed).await.expect("read").is_some());
        keep_recovery(&boxed).await;
        crate::escrow::note_top(&boxed, 7).await.expect("top");
        // A deletion the server did not make revokes nothing and keeps the
        // box as it was.
        let revoked = std::sync::atomic::AtomicU32::new(0);
        let revoke = || async {
            revoked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            3
        };
        fake.go_down();
        assert!(delete_account(&api, &boxed, revoke()).await.is_err());
        assert_eq!(
            revoked.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing revoked"
        );
        assert!(crate::account::read(&boxed).await.expect("read").is_some());
        assert_ne!(
            recovery_left(&boxed).await,
            Vec::<&str>::new(),
            "recovery kept"
        );
        fake.come_back();
        let (deleted, shares_revoked) = delete_account(&api, &boxed, revoke())
            .await
            .expect("deleted");
        assert_eq!(
            (
                revoked.load(std::sync::atomic::Ordering::SeqCst),
                shares_revoked
            ),
            (1, 3)
        );
        assert_eq!(deleted.receipt.len(), 14);
        // vcloud forgets its record of the generations with the account: the
        // device's own is the one floor left (round 9 of the review, 4).
        assert_eq!(crate::escrow::load_top(&boxed).await, Ok(7));
        assert_eq!(crate::account::read(&boxed).await, Ok(None));
        assert_eq!(
            recovery_left(&boxed).await,
            Vec::<&str>::new(),
            "nothing of recovery is kept"
        );
        assert_eq!(
            fake.last_path().as_deref(),
            Some("/cloud/v1/account?confirm=DELETE")
        );
        let (again, _) = delete_account(&api, &boxed, async { 0 })
            .await
            .expect("again");
        assert_eq!(again.receipt, deleted.receipt);
        assert_eq!(
            api.account().await.map_err(|e| e.code),
            Err("not_activated".to_string())
        );
    }

    #[tokio::test]
    async fn the_command_refuses_without_the_word() {
        let fake = Fake::start(2).await;
        let app = fake.app();
        let refused =
            cloud_delete_account(app.handle().clone(), "delete".into(), None, false).await;
        assert_eq!(
            refused.map_err(|e| e.code),
            Err("confirm_required".to_string())
        );
        assert_eq!(fake.requests(), 0);
    }

    /// The command end to end without a lock: the request, the receipt,
    /// the box empty, the activation back to idle, the event to the screens.
    #[tokio::test]
    async fn the_command_deletes_unbinds_and_tells_the_screens() {
        use crate::activate::{ActivationView, Phase};
        use tauri::Listener;
        let fake = Fake::start(2).await;
        fake.add_account();
        let app = fake.app();
        let pq = Arc::new(crate::vault::tests::fake_pq(crate::vault::tests::Stand::Secret(1, [1; 32])));
        veydan_shell::provide::<dyn seams::PqAccount, _, _>(app.handle(), pq.clone());
        crate::account::refresh(&fake.client(), crate::account::boxed(app.handle()).as_ref())
            .await
            .expect("refresh");
        let state = app.state::<Activation>();
        state.set(ActivationView {
            phase: Phase::Done,
            ..ActivationView::IDLE
        });
        let seen = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let heard = seen.clone();
        app.listen(EVENT_DELETED, move |event| {
            heard
                .lock()
                .expect("seen")
                .push(event.payload().to_string());
        });
        let receipt = cloud_delete_account(app.handle().clone(), " DELETE ".into(), None, false)
            .await
            .expect("deleted");
        assert_eq!(receipt.receipt, crate::fake::RECEIPT);
        assert_eq!((receipt.shares_revoked, receipt.from_card), (0, false));
        assert_eq!(
            fake.log().last().map(String::as_str),
            Some("DELETE /cloud/v1/account?confirm=DELETE")
        );
        assert_eq!(crate::account::load(app.handle()).await, Ok(None));
        assert_eq!(state.view(), ActivationView::IDLE);
        // The messenger is told the archive of this device goes nowhere.
        assert_eq!(
            pq.noted(),
            Some(seams::VaultNote { vault: "unknown".into(), closed: false, exposed: vec![], bound: false, moved_at: 0 })
        );
        let seen = seen.lock().expect("seen").clone();
        assert_eq!(seen.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&seen[0]).expect("json");
        assert_eq!(payload["receipt"], crate::fake::RECEIPT);
    }

    /// The fork of words (2026-12-07): while the account has its words
    /// the row of the lock says so, and the lock issues none of its own.
    /// The account deleted, its words are gone: the command tells the
    /// lock that nobody holds its recovery, and the lock issues its own
    /// words again — a lock set after the deletion would have none
    /// otherwise, for good. Through the command and a lock over a data
    /// file, as `lock_set` sets it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_account_deleted_gives_the_lock_its_own_words_back() {
        use veydan_core::{db, Schema};
        use veydan_lock::Lock;
        let fake = Fake::start(2).await;
        fake.add_account();
        let app = fake.app();
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        // As the words of the account left it (`reissue`, step 6).
        assert!(lock.recovery_hold().await.expect("held"));
        app.manage(lock);
        let boxed = crate::account::boxed(app.handle());
        crate::account::refresh(&fake.client(), boxed.as_ref()).await.expect("refresh");
        keep_recovery(boxed.as_ref()).await;

        cloud_delete_account(app.handle().clone(), "DELETE".into(), None, false).await.expect("deleted");
        assert!(recovery_left(boxed.as_ref()).await.is_empty(), "whose the key was and what the wrap was under go too");
        let lock = app.state::<Lock>();
        assert!(!lock.recovery_held().await.expect("row"), "nobody holds the recovery of the lock");
        let own = lock
            .set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .expect("set")
            .expect("the words of the lock");
        lock.recovery_check(&own).await.expect("they open it");
        pool.close().await;
    }

    /// The device lets go of the account between the passes that tell the
    /// lock whose its recovery is, never beside one: a pass that read the
    /// key of the box before it was erased would tell the row, after the
    /// release, that the account holds its recovery — of an account that
    /// is gone (review of pq/fork, round 2, 2). No clock: the task is
    /// polled, and stands at the lane.
    #[tokio::test]
    async fn the_account_is_let_go_of_between_the_passes_of_the_lock_never_beside_one() {
        let fake = Fake::start(2).await;
        fake.add_account();
        let app = fake.app();
        app.manage(crate::second_wrap::Passes::default());
        let boxed = crate::account::boxed(app.handle());
        crate::account::refresh(&fake.client(), boxed.as_ref()).await.expect("refresh");
        keep_recovery(boxed.as_ref()).await;
        let passes = app.state::<crate::second_wrap::Passes>();
        let pass = passes.alone().await;
        let handle = app.handle().clone();
        let receipt =
            DeleteReceipt { deleted_at: 1, receipt: "7K2M-ABCD-EFGH".into(), shares_revoked: 0, from_card: true };
        let unbound = tokio::spawn(async move { unbind(&handle, &receipt).await });
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        assert!(crate::account::read(boxed.as_ref()).await.expect("read").is_some(), "the pass ends first");
        assert_eq!(recovery_left(boxed.as_ref()).await.len(), RECOVERY_KEYS.len());
        drop(pass);
        unbound.await.expect("unbound");
        assert!(crate::account::read(boxed.as_ref()).await.expect("read").is_none());
        assert!(recovery_left(boxed.as_ref()).await.is_empty());
    }

    /// A lock that is set takes its own secret only: a wrong one, or none,
    /// is `lock_wrong` and nothing goes to the server; the right one passes.
    #[tokio::test]
    async fn the_lock_guards_the_deletion() {
        let fake = Fake::start(2).await;
        fake.add_account();
        let app = fake.app_locked(Some("4821"));
        for secret in [Some("0000".to_string()), None] {
            let refused =
                cloud_delete_account(app.handle().clone(), "DELETE".into(), secret, false).await;
            assert_eq!(refused.map_err(|e| e.code), Err(LOCK_WRONG.to_string()));
        }
        assert_eq!(fake.requests(), 0);
        let receipt = cloud_delete_account(
            app.handle().clone(),
            "DELETE".into(),
            Some("4821".into()),
            false,
        )
        .await
        .expect("deleted");
        assert_eq!(receipt.receipt, crate::fake::RECEIPT);
        assert_eq!(fake.requests(), 1);
    }

    /// Without trusted people there is nobody to ask: the receipt says
    /// none were, and the account is deleted all the same.
    #[tokio::test]
    async fn revoking_the_shares_without_trusted_people_asks_nobody() {
        let fake = Fake::start(2).await;
        fake.add_account();
        let app = fake.app();
        let receipt = cloud_delete_account(app.handle().clone(), "DELETE".into(), None, true)
            .await
            .expect("deleted");
        assert_eq!(receipt.shares_revoked, 0);
        assert_eq!(fake.requests(), 1);
    }

    struct Dismissed(Mutex<Vec<String>>);

    impl BotCards for Dismissed {
        fn cards(&self) -> SeamFuture<'_, tokio::sync::mpsc::Receiver<Card>> {
            Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "test")) })
        }
        fn dismiss<'a>(&'a self, id: &'a str) -> SeamFuture<'a, ()> {
            self.0.lock().expect("ids").push(id.to_string());
            Box::pin(async { Ok(()) })
        }
    }

    fn card(t: &str, fields: serde_json::Value) -> Card {
        let fields: Map<String, serde_json::Value> = serde_json::from_value(fields).expect("map");
        Card {
            id: format!("id-{t}"),
            t: t.into(),
            fields,
            at: 1_791_012_345,
        }
    }

    /// The card «account deleted» unbinds this device and is dismissed;
    /// any other card is left alone.
    #[tokio::test]
    async fn the_card_of_the_bot_unbinds_this_device() {
        let fake = Fake::start(2).await;
        let app = fake.app();
        fake.add_account();
        crate::account::refresh(&fake.client(), crate::account::boxed(app.handle()).as_ref())
            .await
            .expect("refresh");
        let boxed = crate::account::boxed(app.handle());
        keep_recovery(boxed.as_ref()).await;
        let cards = Dismissed(Mutex::new(Vec::new()));
        let other = card("plan.expiring", json!({ "plan": "plus", "until": 1 }));
        assert!(!take_card(app.handle(), &cards, &other).await);
        assert!(crate::account::load(app.handle())
            .await
            .expect("load")
            .is_some());
        let deleted = card(
            "account.deleted",
            json!({ "receipt": "7K2M-ABCD-EFGH", "at": 1791012000u64 }),
        );
        assert_eq!(
            receipt_of(&deleted),
            Some(DeleteReceipt {
                deleted_at: 1_791_012_000,
                receipt: "7K2M-ABCD-EFGH".into(),
                shares_revoked: 0,
                from_card: true,
            })
        );
        assert_eq!(
            recovery_left(boxed.as_ref()).await.len(),
            RECOVERY_KEYS.len(),
            "another card keeps it"
        );
        assert!(take_card(app.handle(), &cards, &deleted).await);
        assert_eq!(crate::account::load(app.handle()).await, Ok(None));
        assert_eq!(
            recovery_left(boxed.as_ref()).await,
            Vec::<&str>::new(),
            "nothing of recovery is kept"
        );
        assert_eq!(
            *cards.0.lock().expect("ids"),
            vec!["id-account.deleted".to_string()]
        );
        // A card without its receipt is not the bot's word: nothing happens.
        assert!(receipt_of(&card("account.deleted", json!({}))).is_none());
    }

    /// QA 2026-12-10 R4: the alerts of recovery live for the run of the
    /// app, and those of the account before («your 12 words were read»)
    /// stayed on the screens of the account a link brought. The forget of
    /// a switch, and of a link or a restore for another identity, takes
    /// them; the same identity keeps them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_account_takes_the_alerts_of_the_account_before() {
        use veydan_core::{db, Directory, Schema};
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = veydan_lock::Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some("4821".into()), None, Some("pin".into()), None).await.expect("set");
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(veydan_core::Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        let read = crate::cancel::alert_of(&card("recovery.escrow_read", json!({ "at": 7 }))).expect("alert");
        let alerts = crate::cancel::alerts_of(&handle);

        assert!(alerts.add(read.clone()));
        forget_for_switch(&handle).await.expect("forget");
        assert!(alerts.list().is_empty(), "a switch takes the alerts of the account before");

        // A link for another identity than the one whose Recovery Key is
        // here forgets, and the alerts go; for the same one nothing goes.
        assert!(alerts.add(read.clone()));
        crate::second_wrap::own(account::boxed(&handle).as_ref(), &"a".repeat(64), "addr").await.expect("holder");
        forget_for_link(&handle, &"a".repeat(64)).await.expect("same");
        assert_eq!(alerts.list().len(), 1, "the same identity keeps its alerts");
        forget_for_link(&handle, &"b".repeat(64)).await.expect("other");
        assert!(alerts.list().is_empty(), "another identity takes them");
    }
}
