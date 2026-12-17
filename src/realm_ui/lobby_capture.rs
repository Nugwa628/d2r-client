//! lane lobby: the lobby's 3D captures in the realm window (reference capture 08), the lobby side of the root
//! split of 2026-11-29. realm owns the stage that renders them (`world_host/frontend.rs`,
//! `realm_ui/stage.rs`); this module says what is shown where and splits the UI draw around the captures.
//!
//! - **Order (SOURCE, `lobbybackgroundpanelhd.json`).** The layout lists `MainFigurine` and `Figurine1..8` after the
//!   panels and before `NameTemplate`, `MutedTemplate` and `ClickAreaTemplate`. The lobby UI marks that point in its
//!   draw list (`Members::capture_split`). The window draws the UI up to the mark, the captures into their image
//!   rects, then the rest: names, flames, the chat and tab panels, menus and modals.
//! - **Views.** View 0 is the account's own character, the chosen roster row with its MCP statstring appearance
//!   (`Frontend::looks`). Views 1..8 are the channel members shown in the strip, with their SID_CHATEVENT
//!   statstrings (`LobbyMember::statstring`). Rects are `Members::figures` in window pixels (`d2r_ui lobby::capture`
//!   has the camera and players of each view).
//! - **Alpha (reference-measured, ref 08).** The captures hold only the character: the panel's stone and the grass
//!   band show behind them.

use d2r_ui::draw::DrawList;

use super::{Frontend, Screen};
#[cfg(d2r_world_host)]
use super::stage::{LobbyView, LobbyWho};

/// Who a capture view shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Who<'a> {
    /// The account's own character: its roster name (the stage's select heroes carry the same look).
    Own(&'a str),
    /// A channel member: the server's user name and its raw chat statstring.
    Member { user: &'a str, statstring: &'a [u8] },
}

/// One capture to draw this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct View<'a> {
    /// `captureInView` (0 main, 1..8 strip slots)
    pub view: usize,
    /// the image rect in window pixels (x, y, w, h)
    pub rect: [f32; 4],
    pub who: Who<'a>,
}

/// The lobby's captures and where the UI draw splits around them, or None (not the lobby, or nothing to show).
pub fn views(front: &Frontend) -> Option<(usize, Vec<View<'_>>)> {
    if front.screen != Screen::Lobby {
        return None;
    }
    let m = &front.lobby.members;
    let split = m.capture_split?;
    let own = front.chosen.and_then(|i| front.rows.get(i)).map(|(r, _)| r.name.as_str());
    let views: Vec<View<'_>> = m
        .figures
        .iter()
        .filter_map(|f| {
            let who = match (&f.user, own) {
                (None, Some(name)) => Who::Own(name),
                (None, None) => return None,
                (Some(user), _) => {
                    let member = front.lobby_ext.members.iter().find(|x| &x.user == user)?;
                    Who::Member { user: member.user.as_str(), statstring: &member.statstring }
                }
            };
            Some(View { view: f.view, rect: [f.rect.x, f.rect.y, f.rect.w, f.rect.h], who })
        })
        .collect();
    (!views.is_empty()).then_some((split, views))
}

/// Hand the layout's views to the stage without copying member names or statstrings.
#[cfg(d2r_world_host)]
pub fn stage_views(views: Vec<View<'_>>) -> Vec<LobbyView<'_>> {
    views
        .into_iter()
        .map(|v| LobbyView {
            view: v.view,
            rect: v.rect,
            who: match v.who {
                Who::Own(name) => LobbyWho::Own(name),
                Who::Member { user, statstring } => LobbyWho::Member { user, statstring },
            },
        })
        .collect()
}

/// Move the foreground into its own draw list. Quads have already been clipped when added.
pub fn split_list(list: &mut DrawList, at: usize) -> DrawList {
    let mut foreground = DrawList::new();
    foreground.quads = list.quads.split_off(at.min(list.quads.len()));
    foreground
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::draw::{Rect, Tex};
    use d2r_ui::frontend::lobby::members::{Figure, LobbyMember};
    use d2r_ui::frontend::CharacterRow;

    #[test]
    fn views_follow_the_strip_and_the_chosen_character() {
        let mut f = Frontend::default();
        assert!(views(&f).is_none());
        f.screen = Screen::Lobby;
        assert!(views(&f).is_none(), "no lobby draw yet");
        f.rows = vec![(CharacterRow { name: "Liz".into(), ..CharacterRow::default() }, 2)];
        f.chosen = Some(0);
        f.lobby_ext.members = vec![LobbyMember { user: "Bob*acc".into(), statstring: vec![1, 2, 3], ..LobbyMember::default() }];
        let r = |x: f32| Rect { x, y: 10., w: 20., h: 30. };
        f.lobby.members.figures = vec![
            Figure { view: 0, rect: r(0.), user: None },
            Figure { view: 1, rect: r(100.), user: Some("Bob*acc".into()) },
            Figure { view: 2, rect: r(200.), user: Some("gone*acc".into()) },
        ];
        f.lobby.members.capture_split = Some(7);
        let (split, v) = views(&f).expect("views");
        assert_eq!(split, 7);
        assert_eq!(v.len(), 2, "a member that left is not shown");
        assert_eq!(v[0], View { view: 0, rect: [0., 10., 20., 30.], who: Who::Own("Liz") });
        assert_eq!(v[1].who, Who::Member { user: "Bob*acc", statstring: &[1, 2, 3] });
        assert_eq!(v[1].rect, [100., 10., 20., 30.]);
        f.chosen = None;
        let (split, v) = views(&f).expect("members without a main portrait");
        assert_eq!((split, v.len(), v[0].view), (7, 1, 1));
        f.lobby_ext.members.clear();
        assert!(views(&f).is_none());
        f.screen = Screen::Select;
        assert!(views(&f).is_none());
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn nine_views_keep_the_selected_row_member_bytes_and_physical_rects() {
        let mut f = Frontend::default();
        f.screen = Screen::Lobby;
        f.chosen = Some(1);
        for name in ["Other", "Chosen"] {
            f.rows.push((CharacterRow { name: name.into(), ..Default::default() }, 0));
        }
        f.lobby.members.capture_split = Some(5);
        for view in 0..=8 {
            let rect = Rect { x: 41. * view as f32, y: 29., w: 37., h: 33. };
            let user = (view != 0).then(|| format!("Member{view}"));
            if let Some(name) = &user {
                f.lobby_ext.members.push(LobbyMember { user: name.clone(), statstring: vec![view as u8; 3], ..Default::default() });
            }
            f.lobby.members.figures.push(Figure { view, rect, user });
        }
        f.lobby_ext.members.reverse();
        let (split, requests) = views(&f).unwrap();
        let stages = stage_views(requests);
        assert_eq!((split, stages.len()), (5, 9));
        for (i, request) in stages.iter().enumerate() {
            assert_eq!(request.view, i);
            assert_eq!(request.rect, [41. * i as f32, 29., 37., 33.]);
            match request.who {
                LobbyWho::Own(name) => assert_eq!((i, name), (0, "Chosen")),
                LobbyWho::Member { user, statstring } => {
                    assert!(i > 0);
                    assert_eq!(user, format!("Member{i}"));
                    assert_eq!(statstring, &[i as u8; 3]);
                }
            }
        }
        f.lobby_ext.members.retain(|m| m.user != "Member3");
        let (_, requests) = views(&f).unwrap();
        assert_eq!(requests.iter().map(|r| r.view).collect::<Vec<_>>(), [0, 1, 2, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn the_split_keeps_every_quad_in_order() {
        let mut list = DrawList::new();
        for i in 0..5 {
            list.quad(Tex::White, [0.; 4], [i as f32, 0., 1., 1.], [1.; 4]);
        }
        let mut under = list;
        let over = split_list(&mut under, 2);
        assert_eq!((under.quads.len(), over.quads.len()), (2, 3));
        assert_eq!(under.quads[1].dst[0], 1.);
        assert_eq!(over.quads[0].dst[0], 2.);
        assert!(split_list(&mut under, 99).quads.is_empty());
        assert_eq!(under.quads.len(), 2);
    }
}
