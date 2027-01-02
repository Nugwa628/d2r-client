//! An admitted connection owns both reservations. The UI can retain the sink for
//! reporting indefinitely, so it can only borrow the network owner's guards.
use super::stash_slot::StashSlot;
use super::*;
use d2_gs::stash::Snapshot;
use std::sync::Weak;

const MAX_IMAGE: usize = 1_048_575;

pub(crate) struct Writeback {
    _directories: Vec<std::fs::File>,
    _character: Reservation,
    stash: Option<Mutex<StashSlot>>,
}

impl Writeback {
    pub(super) fn reserve(
        game: &OpenGame,
        directories: Vec<std::fs::File>,
        character: Reservation,
        shared: bool,
    ) -> io::Result<Arc<Self>> {
        let stash = if shared {
            let path = &game.sink.path;
            let (mut slot, tables) = {
                let state = game.sink.lock();
                let Target::Native(target) = &state.target else {
                    return Err(invalid("shared stash requires a native character"));
                };
                (StashSlot::acquire(path, &target.image.identity, MAX_IMAGE)?, target.tables)
            };
            // Recovery may replace either primary. Do this before the upload
            // handle denies replacement and before comparing the roster bytes.
            slot.check_unchanged()?;
            let recovering = sibling(slot.path(), "pair").try_exists()?;
            stash_pair::recover(path, slot.path(), tables)?;
            if recovering {
                use std::io::Read;
                #[cfg(windows)]
                use std::os::windows::fs::OpenOptionsExt;
                #[cfg(unix)]
                use crate::unix_fs_compat::OpenOptionsExt;
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .custom_flags(0x0020_0000) // OPEN_REPARSE_POINT
                    .open(slot.path())?;
                let meta = file.metadata()?;
                if !meta.is_file() || linked(&meta) || meta.len() > MAX_IMAGE as u64 {
                    return Err(invalid("unsafe recovered shared stash"));
                }
                let mut bytes = Vec::new();
                file.take(MAX_IMAGE as u64 + 1).read_to_end(&mut bytes)?;
                slot.refresh_after_write(Some(&bytes))?;
            }
            slot.check_unchanged()?;
            Some(Mutex::new(slot))
        } else {
            let path = &game.sink.path;
            let pending_pair = {
                let state = game.sink.lock();
                if let Target::Native(target) = &state.target {
                    super::stash_slot::pending_journal_path(path, &target.image.identity)
                } else {
                    None
                }
            };
            if let Some(journal) = pending_pair {
                // Never overwrite a character save while a paired shared-stash
                // journal is still pending recovery in this directory.
                match std::fs::symlink_metadata(&journal) {
                    Ok(_) => {
                        return Err(invalid(format!(
                            "An interrupted shared save journal ({}) is pending in this directory. \
                             Reopen with shared stash enabled to recover it before playing.",
                            journal.display()
                        )));
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            None
        };
        Ok(Arc::new(Self {
            _directories: directories,
            _character: character,
            stash,
        }))
    }

    fn stash(&self) -> io::Result<std::sync::MutexGuard<'_, StashSlot>> {
        self.stash
            .as_ref()
            .ok_or_else(|| invalid("missing shared stash reservation"))?
            .lock()
            .map_err(|_| invalid("shared save was interrupted"))
    }
}

#[derive(Debug)]
pub(super) struct SharedState {
    guards: Weak<Writeback>,
    generation: u64,
    final_saved: bool,
}

fn validate_stash(bytes: &[u8], target: &NativeTarget) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE {
        return Err(invalid("invalid shared stash length"));
    }
    // The full retail image includes unrelated opaque Chronicle data. Never
    // replace it with a projection or a normalized rendering of the input.
    let stash = d2_save::stash::Stash::parse_native(bytes, target.tables)?;
    if stash.encode_native(target.tables)?.as_slice() != bytes {
        return Err(invalid("shared stash did not round-trip exactly"));
    }
    Ok(())
}

impl SinkState {
    pub(super) fn fail_shared(&mut self, message: impl Into<String>) {
        self.receipt = None;
        if self.errors.is_empty() {
            self.errors.push(message.into());
        }
    }

    pub(super) fn finish_shared(&mut self, exit: Option<&[u8]>) {
        if !self.errors.is_empty() {
            return;
        }
        if !self.shared.as_ref().is_some_and(|shared| shared.final_saved)
            || !matches!(exit, Some([GAME_EXIT]))
        {
            self.fail_shared("the game ended without a final shared save followed by exit");
        } else if self.after_leave == 0 {
            // left() also runs on cleanup. It cannot retroactively qualify a
            // pre-drain pair. Only the server's B0 followed by exact 06 can.
            if !self.game_end_seen || self.shared_guards().is_err() {
                self.fail_shared("early final shared save without a live host termination sequence");
                return;
            }
            self.after_leave = 1;
            // The final sealed this stream. Reuse the committed bytes without
            // reopening the file or replacing the checkpoint backup again.
            if let (Some(receipt), Target::Native(target)) = (&mut self.receipt, &self.target) {
                receipt.written(target.expected.clone());
            }
        }
    }

    fn shared_guards(&self) -> io::Result<Arc<Writeback>> {
        if self.ended || !self.errors.is_empty() || self.dropped_since_save {
            return Err(invalid("shared save session is no longer writable"));
        }
        self.shared
            .as_ref()
            .and_then(|s| s.guards.upgrade())
            .ok_or_else(|| invalid("no active shared save admission"))
    }

    fn apply_shared(&mut self, path: &Path, snapshot: &Snapshot) -> io::Result<()> {
        let guards = self.shared_guards()?;
        let Some(shared) = &mut self.shared else {
            return Err(invalid("missing shared save state"));
        };
        if shared.final_saved || shared.generation.checked_add(1) != Some(snapshot.generation) {
            return Err(invalid("unexpected shared save generation or save after final"));
        }
        let Target::Native(target) = &mut self.target else {
            return Err(invalid("shared save requires a native character"));
        };
        let returned = native_image(&snapshot.character, target.tables).map_err(invalid)?;
        if returned.identity != target.image.identity || (target.image.dead_hardcore && !returned.dead_hardcore) {
            return Err(invalid("shared save changed character identity or reversed a hardcore death"));
        }
        target.image.dead_hardcore = returned.dead_hardcore;
        validate_stash(&snapshot.stash, target)?;
        let mut slot = guards.stash()?;
        slot.check_unchanged()?;
        stash_pair::commit(
            path,
            slot.path(),
            &target.expected,
            slot.bytes(),
            &snapshot.character,
            &snapshot.stash,
            target.tables,
        )?;
        slot.refresh_after_write(Some(&snapshot.stash))?;
        target.expected.clone_from(&snapshot.character);
        shared.generation = snapshot.generation;
        shared.final_saved = snapshot.final_save;
        self.awaiting_native_admission = false;
        self.written += 1;
        // The server itself names the final one.
        self.final_image = snapshot.final_save.then(|| FinalImage {
            size: snapshot.character.len() as u32, drops: self.delivered_drops, written: Some(snapshot.character.clone()),
        });
        if snapshot.final_save && self.left {
            self.after_leave += 1;
            if let Some(receipt) = &mut self.receipt {
                receipt.written(snapshot.character.clone());
            }
        }
        Ok(())
    }
}

impl SaveSink {
    pub(super) fn register_shared(&self, guards: &Arc<Writeback>, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.lock();
        if state.ended
            || state.written != 0
            || !state.errors.is_empty()
            || state.assembler.in_progress()
            || !matches!(&state.target, Target::Native(t) if t.expected == bytes)
        {
            return Err(invalid("the native save changed before shared admission"));
        }
        state.shared = Some(SharedState {
            guards: Arc::downgrade(guards),
            generation: 0,
            final_saved: false,
        });
        Ok(())
    }

    pub(super) fn is_shared(&self) -> bool {
        self.lock().shared.is_some()
    }

    pub(crate) fn shared_upload(&self) -> io::Result<Vec<u8>> {
        let mut state = self.lock();
        let result = Self::prepare_upload(&state);
        if let Err(error) = &result
            && state.shared.is_some()
            && !state.ended
        {
            state.fail_shared(error.to_string());
        }
        result
    }

    fn prepare_upload(state: &SinkState) -> io::Result<Vec<u8>> {
        let guards = state.shared_guards()?;
        let slot = guards.stash()?;
        slot.check_unchanged()?;
        let Target::Native(target) = &state.target else {
            return Err(invalid("shared upload requires a native character"));
        };
        match slot.bytes() {
            None => Ok(Vec::new()),
            Some(bytes) => {
                validate_stash(bytes, target)?;
                Ok(bytes.to_vec())
            }
        }
    }

    pub(crate) fn shared_failure(&self, error: &io::Error) {
        let mut state = self.lock();
        if state.shared.is_some() && !state.ended {
            state.fail_shared(error.to_string());
        }
    }

    pub(crate) fn shared_snapshot(&self, snapshot: &Snapshot) -> io::Result<()> {
        let mut state = self.lock();
        let result = state.apply_shared(&self.path, snapshot);
        if let Err(error) = &result
            && state.shared.is_some()
            && !state.ended
        {
            state.fail_shared(error.to_string());
        }
        drop(state);
        self.changed.notify_all();
        result
    }
}

#[cfg(all(test, windows))]
mod tests;
