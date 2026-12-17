use std::collections::BTreeMap;
use std::net::SocketAddr;

/// A zero-based act observed in the server's Load Act world snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmedAct(u8);

impl ConfirmedAct {
    pub(crate) fn from_world_index(act: u8) -> Option<Self> {
        (act < 5).then_some(Self(act))
    }
}

/// Index for the existing stage builder. Act I is the visual default for unknown acts.
#[cfg(any(d2r_world_host, test))]
pub(super) fn stage_index(confirmed: Option<ConfirmedAct>) -> u8 {
    confirmed.map_or(0, |act| act.0)
}

/// Lives in one signed-in worker, so separate accounts and BNCS sessions cannot share observations.
pub(super) struct PreviewActs {
    title: String,
    endpoint: SocketAddr,
    characters: BTreeMap<String, (u8, ConfirmedAct)>,
}

impl PreviewActs {
    pub(super) fn new(title: String, endpoint: SocketAddr) -> Self {
        Self { title, endpoint, characters: BTreeMap::new() }
    }

    pub(super) fn reopen(&mut self, title: &str, endpoint: SocketAddr) {
        if self.title != title || self.endpoint != endpoint {
            self.characters.clear();
            self.title = title.into();
            self.endpoint = endpoint;
        }
    }

    pub(super) fn remember(&mut self, character: &str, class: u8, act: ConfirmedAct) {
        self.characters.insert(character.to_ascii_lowercase(), (class, act));
    }

    pub(super) fn get(&self, character: &str, class: u8) -> Option<ConfirmedAct> {
        let &(observed_class, act) = self.characters.get(&character.to_ascii_lowercase())?;
        (observed_class == class).then_some(act)
    }

    pub(super) fn forget(&mut self, character: &str) {
        self.characters.remove(&character.to_ascii_lowercase());
    }

    pub(super) fn retain(&mut self, mut listed: impl FnMut(&str, u8) -> bool) {
        self.characters.retain(|name, (class, _)| listed(name, *class));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn endpoint(port: u16) -> SocketAddr {
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port)
    }

    const FIRST: SocketAddr = endpoint(6112);
    const SECOND: SocketAddr = endpoint(6113);
    const ACT_V: ConfirmedAct = ConfirmedAct(4);
    const BARBARIAN: u8 = 4;
    const SORCERESS: u8 = 1;

    #[test]
    fn only_a_valid_world_act_can_replace_unknown() {
        for index in 0..5 {
            assert_eq!(stage_index(ConfirmedAct::from_world_index(index)), index);
        }
        assert_eq!(ConfirmedAct::from_world_index(5), None);
        assert_eq!(ConfirmedAct::from_world_index(0xff), None);
        assert_eq!(stage_index(None), 0);
        assert_ne!(ConfirmedAct::from_world_index(0), None);
    }

    #[test]
    fn same_realm_reopen_keeps_each_characters_last_observation() {
        let mut acts = PreviewActs::new("Realm".into(), FIRST);
        assert_eq!(acts.get("Barbarian", BARBARIAN), None);
        acts.remember("Barbarian", BARBARIAN, ACT_V);
        acts.reopen("Realm", FIRST);
        assert_eq!(acts.get("barbarian", BARBARIAN), Some(ACT_V));
        assert_eq!(acts.get("Barbarian", SORCERESS), None);
        assert_eq!(acts.get("Sorceress", SORCERESS), None);
        acts.remember("Barbarian", BARBARIAN, ConfirmedAct(2));
        assert_eq!(acts.get("Barbarian", BARBARIAN), Some(ConfirmedAct(2)));
    }

    #[test]
    fn new_worker_or_different_realm_discards_prior_observations() {
        let mut acts = PreviewActs::new("Realm".into(), FIRST);
        acts.remember("Barbarian", BARBARIAN, ACT_V);
        assert_eq!(PreviewActs::new("Realm".into(), FIRST).get("Barbarian", BARBARIAN), None);
        acts.reopen("Other realm", FIRST);
        assert_eq!(acts.get("Barbarian", BARBARIAN), None);
        acts.remember("Barbarian", BARBARIAN, ACT_V);
        acts.reopen("Other realm", SECOND);
        assert_eq!(acts.get("Barbarian", BARBARIAN), None);
    }

    #[test]
    fn deleted_or_missing_character_cannot_reuse_an_act() {
        let mut acts = PreviewActs::new("Realm".into(), FIRST);
        acts.remember("Barbarian", BARBARIAN, ACT_V);
        acts.remember("Sorceress", SORCERESS, ConfirmedAct(2));
        acts.forget("BARBARIAN");
        assert_eq!(acts.get("Barbarian", BARBARIAN), None);
        acts.remember("Barbarian", BARBARIAN, ACT_V);
        acts.retain(|name, class| name == "sorceress" && class == SORCERESS);
        assert_eq!(acts.get("Barbarian", BARBARIAN), None);
        assert_eq!(acts.get("Sorceress", SORCERESS), Some(ConfirmedAct(2)));
    }
}
