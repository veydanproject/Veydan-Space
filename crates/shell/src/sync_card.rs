// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the card of this device in the sync vault says
//! (`veydan_sync_host::devices`, platform-spec 9.8, «Карточка
//! устройства»): the standing of the post-quantum secret of the account,
//! asked of the seam [`PqAccount`] at the moment of the write by its
//! generation alone ([`PqAccount::held_generation`]), and the build. A
//! product without the messenger has no such seam, and a messenger that is
//! not up answers nothing: the device writes no card and tells every other
//! device as «unknown».

use crate::seams::{self, PqAccount, PqHolds};
use tauri::{AppHandle, Runtime};
use veydan_core::BoxFuture;
use veydan_sync_host::{PqSource, PqStanding};

pub(crate) struct SeamSource<R: Runtime> {
    pub(crate) app: AppHandle<R>,
}

/// The standing in the words of the sync host.
pub(crate) fn standing_of(held: PqHolds) -> PqStanding {
    match held {
        PqHolds::None => PqStanding::None,
        PqHolds::Holds(generation) => PqStanding::Holds(generation),
        PqHolds::Unconfirmed { record_generation } => PqStanding::Unconfirmed {
            record: record_generation,
        },
    }
}

impl<R: Runtime> PqSource for SeamSource<R> {
    fn standing(&self) -> BoxFuture<'_, Option<PqStanding>> {
        Box::pin(async move {
            let pq = seams::seam::<dyn PqAccount, _, _>(&self.app)?;
            pq.held_generation().await.ok().map(standing_of)
        })
    }

    fn held_mark(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let pq = seams::seam::<dyn PqAccount, _, _>(&self.app)?;
            pq.held_mark().await.ok().flatten()
        })
    }

    fn build(&self) -> String {
        let info = self.app.package_info();
        format!("{} {}", info.name, info.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seams::{CloudError, PqAdopted, PqCarried, PqHeld, SeamFuture};
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use zeroize::Zeroizing;

    #[test]
    fn the_standing_says_the_generation_and_never_the_secret() {
        let secret = PqHeld::Secret(PqCarried {
            generation: 3,
            secret: Zeroizing::new([7; 32]),
        });
        assert_eq!(standing_of(PqHolds::from(&secret)), PqStanding::Holds(3));
        let unconfirmed = PqHeld::Unconfirmed {
            record_generation: 4,
        };
        assert_eq!(
            standing_of(PqHolds::from(&unconfirmed)),
            PqStanding::Unconfirmed { record: 4 }
        );
        assert_eq!(standing_of(PqHolds::from(&PqHeld::None)), PqStanding::None);
    }

    /// A messenger of the tests: it holds generation 3, or is not up;
    /// `unsettled`: its record has not come back from the relays.
    struct Messenger {
        up: bool,
        unsettled: bool,
    }

    fn refused<'a, T: Send + 'a>() -> SeamFuture<'a, T> {
        Box::pin(async { Err(CloudError::new("not_up", "the messenger is not up")) })
    }

    impl PqAccount for Messenger {
        fn account(&self) -> SeamFuture<'_, String> {
            refused()
        }
        fn held(&self) -> SeamFuture<'_, PqHeld> {
            match self.up {
                true => Box::pin(async {
                    Ok(PqHeld::Secret(PqCarried {
                        generation: 3,
                        secret: Zeroizing::new([7; 32]),
                    }))
                }),
                false => refused(),
            }
        }
        fn look(&self) -> SeamFuture<'_, PqHeld> {
            refused()
        }
        fn settled(&self) -> SeamFuture<'_, bool> {
            let settled = !self.unsettled;
            Box::pin(async move { Ok(settled) })
        }
        fn settled_as<'a>(&'a self, mark: &'a str) -> SeamFuture<'a, bool> {
            // Of the secret it holds ([7; 32]), and of no other.
            let settled = self.up && !self.unsettled && mark == "key-of-7";
            Box::pin(async move { Ok(settled) })
        }
        fn key_mark<'a>(&'a self, pq: &'a PqCarried) -> SeamFuture<'a, Option<String>> {
            Box::pin(async move { Ok(Some(format!("key-of-{}", pq.secret[0]))) })
        }
        fn adopt(&self, _: PqCarried) -> SeamFuture<'_, PqAdopted> {
            refused()
        }
        fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>> {
            refused()
        }
        fn escrow_noted<'a>(&'a self, _: u32, _: Option<&'a str>) -> SeamFuture<'a, ()> {
            refused()
        }
    }

    /// The standing is the seam's, by the default of `held_generation`; a
    /// product without the seam, or a messenger that does not answer, has
    /// none.
    #[test]
    fn the_standing_is_asked_of_the_seam_and_none_without_it() {
        let ask = |app: &tauri::App<tauri::test::MockRuntime>| {
            let source = SeamSource {
                app: app.handle().clone(),
            };
            tauri::async_runtime::block_on(source.standing())
        };
        assert_eq!(ask(&tauri::test::mock_app()), None, "no seam");
        for (up, standing) in [(true, Some(PqStanding::Holds(3))), (false, None)] {
            let app = tauri::test::mock_app();
            let pq: Arc<dyn PqAccount> = Arc::new(Messenger { up, unsettled: false });
            seams::provide(&app, pq);
            assert_eq!(ask(&app), standing, "up {up}");
        }
    }

    /// A secret whose record has not come back from the relays is not
    /// told as held: the other devices read the card as «a copy of the
    /// secret of this generation lives there» (the sync vault waits for
    /// one before it is wrapped under the secret), and of two devices
    /// that made a secret each one yields. Nor is the device one to be
    /// confirmed: it has no standing to tell, and writes no card.
    #[test]
    fn a_secret_the_account_has_not_settled_on_is_not_told_as_held() {
        let app = tauri::test::mock_app();
        let pq: Arc<dyn PqAccount> = Arc::new(Messenger { up: true, unsettled: true });
        seams::provide(&app, pq);
        let source = SeamSource { app: app.handle().clone() };
        assert_eq!(
            tauri::async_runtime::block_on(source.standing()),
            None
        );
        assert_eq!(
            tauri::async_runtime::block_on(source.held_mark()),
            None,
            "nor is its key named"
        );
    }

    /// Beside the generation the card names the key the secret gives
    /// (`held_fp`): the mark of the seam for the secret the standing
    /// tells of, none without the seam or from a messenger that does not
    /// answer.
    #[test]
    fn the_key_of_the_secret_held_is_named_by_the_mark_of_the_seam() {
        let ask = |app: &tauri::App<tauri::test::MockRuntime>| {
            let source = SeamSource { app: app.handle().clone() };
            tauri::async_runtime::block_on(source.held_mark())
        };
        assert_eq!(ask(&tauri::test::mock_app()), None, "no seam");
        for (up, mark) in [(true, Some("key-of-7".to_string())), (false, None)] {
            let app = tauri::test::mock_app();
            let pq: Arc<dyn PqAccount> = Arc::new(Messenger { up, unsettled: false });
            seams::provide(&app, pq);
            assert_eq!(ask(&app), mark, "up {up}");
        }
    }
}
