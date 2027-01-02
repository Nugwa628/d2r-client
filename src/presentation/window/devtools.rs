//! The commands of the DevTools mod in the chat line and its answers in the game's chat.

use super::super::chat_window::ChatWindow;
use super::super::message_log::MessageLogPresenter;
use super::{Action, Snapshot};
use crate::mods::devtools::link::{Session, link};
use crate::mods::devtools::typed;
use crate::mods::kit;
use crate::wire::commands::WireCommand;

#[derive(Default)]
pub(super) struct Window {
    /// The commands of the game that this window shows. Its last frames can come when the next game runs already.
    session: Option<Session<'static>>,
}

impl Window {
    /// Binds the window to its game with the first thing that the game shows.
    pub(super) fn follow(&mut self, snapshot: &Snapshot) -> Session<'static> {
        if self.session.is_none() && !snapshot.hud.character_name.is_empty() {
            self.session = Some(link().session());
        }
        self.session()
    }

    fn session(&self) -> Session<'static> {
        self.session.unwrap_or_else(|| link().session())
    }

    /// Takes a typed line that is a command. Everything else goes to the game.
    pub(super) fn takes(&self, action: &Action) -> bool {
        matches!(action, Action::Wire(WireCommand::Say { text }) if typed::take(&text.text(), self.session()))
    }

    /// Shows the answers of typed commands.
    pub(super) fn exchange(&self, log: &mut MessageLogPresenter, window: &mut ChatWindow) {
        for (good, text) in self.session().take_notices() {
            log.push_local(&text, 4);
            window.push_local(&text, if good { kit::GOOD } else { kit::BAD });
        }
    }
}
