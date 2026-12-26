//! Which page is showing, the history behind it, and the side panel.

// Rust guideline compliant 2026-10-09

use std::{collections::HashMap, sync::Arc};

use gpui::{Bounds, Context, Pixels, Point, Size};
use std::{cell::RefCell, rc::Rc};

use crate::kit::scroll::ScrollbarHandle;

/// Shared by the shell and the active page. The shell renders after the page
/// and reads its current scroll target, including changes within a route.
#[derive(Default, Clone)]
pub(crate) struct MainScroll(Rc<RefCell<Option<Box<dyn ScrollbarHandle>>>>);

impl std::fmt::Debug for MainScroll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainScroll")
            .field("bound", &self.0.borrow().is_some())
            .finish()
    }
}

impl MainScroll {
    pub fn clear(&self) {
        self.0.borrow_mut().take();
    }
    pub fn bind<'a, H: ScrollbarHandle + Clone>(&self, handle: &'a H) -> &'a H {
        self.0.replace(Some(Box::new(handle.clone())));
        handle
    }
}

/// The fixed track spans the entire page, even when only rows below a
/// pinned header scroll. Keep the underlying handle's exact travel distance.
#[derive(Clone)]
pub(crate) struct MainTrack(pub MainScroll, pub Pixels);

impl ScrollbarHandle for MainTrack {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0
            .0
            .borrow()
            .as_ref()
            .map_or_else(Default::default, |h| h.viewport_bounds())
    }
    fn offset(&self) -> Point<Pixels> {
        self.0
            .0
            .borrow()
            .as_ref()
            .map_or_else(Default::default, |h| h.offset())
    }
    fn content_size(&self) -> Size<Pixels> {
        let mut size = Size::default();
        if let Some(h) = self.0.0.borrow().as_ref() {
            size.height = self.1
                + (h.content_size().height - h.viewport_bounds().size.height).max(gpui::px(0.));
        }
        size
    }
    fn set_offset(&self, offset: Point<Pixels>) {
        if let Some(h) = self.0.0.borrow().as_ref() {
            h.set_offset(offset);
        }
    }
    fn start_drag(&self) {
        if let Some(h) = self.0.0.borrow().as_ref() {
            h.start_drag();
        }
    }
    fn end_drag(&self) {
        if let Some(h) = self.0.0.borrow().as_ref() {
            h.end_drag();
        }
    }
}

use overture_library::{AlbumId, TrackId};

/// A page of the main area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
    /// Coverflow and shelves.
    Home,
    /// Every track.
    Songs,
    /// Album grid.
    Albums,
    /// One album.
    Album(AlbumId),
    /// Artist grid.
    Artists,
    /// One artist, by index in the library's artists.
    Artist(usize),
    /// Favorite tracks.
    Favorites,
    /// Playlist grid.
    Playlists,
    /// One playlist, by database id.
    Playlist(i64),
    /// Results for the search field.
    Search,
    /// Settings.
    Settings,
    /// One smart playlist, by database id.
    SmartPlaylist(i64),
    /// Genre grid.
    Genres,
    /// One genre.
    Genre(Name),
    /// Composer list.
    Composers,
    /// One composer.
    Composer(Name),
    /// Folder browser at the library's top folder.
    Folders,
    /// Folder browser at one folder, by path.
    Folder(Name),
    /// Decades with their years.
    Years,
    /// One decade, by its first year.
    Decade(u16),
    /// Listening statistics.
    Stats,
    /// Problems found in the library, with fixes.
    Health,
    /// The playing track, full size.
    NowPlaying,
}

/// A genre, composer or folder path interned by the [`Router`], so routes stay `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Name(u32);

/// Append-only table of the names routes refer to.
#[derive(Debug, Default)]
struct Names {
    all: Vec<Arc<str>>,
    ids: HashMap<Arc<str>, Name>,
}

impl Names {
    fn intern(&mut self, text: &str) -> Name {
        if let Some(&name) = self.ids.get(text) {
            return name;
        }
        let name = Name(u32::try_from(self.all.len()).unwrap_or(u32::MAX));
        let text: Arc<str> = Arc::from(text);
        self.all.push(Arc::clone(&text));
        self.ids.insert(text, name);
        name
    }

    fn get(&self, name: Name) -> Arc<str> {
        self.all
            .get(name.0 as usize)
            .map_or_else(|| Arc::from(""), Arc::clone)
    }
}

/// What the right-hand panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    /// Upcoming tracks.
    Queue,
    /// Lyrics of the current track.
    Lyrics,
}

/// A request to scroll the songs table to one track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reveal {
    /// Grows with each request, so views can tell a new one from one they handled.
    pub serial: u64,
    /// The track to bring into view.
    pub track: TrackId,
}

/// Navigation state shared by every view.
#[derive(Debug)]
pub struct Router {
    pub(crate) scroll: MainScroll,
    /// The page showing.
    pub route: Route,
    /// The open side panel.
    pub panel: Option<Panel>,
    /// Whether the lyrics panel is expanded over the main content area.
    pub lyrics_expanded: bool,
    /// Custom user-dragged width of the lyrics side panel, in pixels.
    pub lyrics_width: Option<f32>,
    /// The last track asked to be shown in the songs table.
    pub reveal: Option<Reveal>,
    serial: u64,
    back: Vec<Route>,
    forward: Vec<Route>,
    names: Names,
}

impl Default for Router {
    fn default() -> Self {
        Self {
            scroll: MainScroll::default(),
            route: Route::Home,
            panel: None,
            lyrics_expanded: false,
            lyrics_width: None,
            reveal: None,
            serial: 0,
            back: Vec::new(),
            forward: Vec::new(),
            names: Names::default(),
        }
    }
}

impl Router {
    /// Shows `route`, remembering the current page for [`Router::back`].
    pub fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        if route == self.route && !self.lyrics_expanded {
            return;
        }
        if route != self.route {
            self.back.push(self.route);
            self.forward.clear();
            self.route = route;
            self.reveal = None;
        }
        self.lyrics_expanded = false;
        cx.notify();
    }

    /// Shows `route` and asks the page there to bring `track` into view.
    ///
    /// The request lasts until the route changes, so only the page it was
    /// made for acts on it.
    pub fn reveal_song(&mut self, route: Route, track: TrackId, cx: &mut Context<Self>) {
        self.go(route, cx);
        let serial = self.serial + 1;
        self.serial = serial;
        self.reveal = Some(Reveal { serial, track });
        cx.notify();
    }

    /// Returns to the previous page.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        if let Some(route) = self.back.pop() {
            self.forward.push(self.route);
            self.route = route;
            self.reveal = None;
            self.lyrics_expanded = false;
            cx.notify();
        }
    }

    /// Undoes [`Router::back`].
    pub fn forward(&mut self, cx: &mut Context<Self>) {
        if let Some(route) = self.forward.pop() {
            self.back.push(self.route);
            self.route = route;
            self.reveal = None;
            self.lyrics_expanded = false;
            cx.notify();
        }
    }

    /// Whether there is a page to go back to.
    #[must_use]
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Whether there is a page to go forward to.
    #[must_use]
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// The [`Name`] standing for `text`, the same one each time.
    pub fn intern(&mut self, text: &str) -> Name {
        self.names.intern(text)
    }

    /// The text `name` stands for; empty for a name this router never made.
    #[must_use]
    pub fn name(&self, name: Name) -> Arc<str> {
        self.names.get(name)
    }

    /// Shows the page of route `make` builds from the interned `text`.
    pub fn go_named(&mut self, make: fn(Name) -> Route, text: &str, cx: &mut Context<Self>) {
        let name = self.intern(text);
        self.go(make(name), cx);
    }

    /// Opens `panel`, or closes it when it is already open.
    pub fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = if self.panel == Some(panel) {
            None
        } else {
            Some(panel)
        };
        if self.panel != Some(Panel::Lyrics) {
            self.lyrics_expanded = false;
        }
        cx.notify();
    }

    /// Toggles the lyrics panel between full-width expanded mode and its sidebar width.
    pub fn toggle_lyrics_expanded(&mut self, cx: &mut Context<Self>) {
        self.lyrics_expanded = !self.lyrics_expanded;
        cx.notify();
    }

    /// Sets (or resets with `None`) the custom width of the lyrics side panel.
    pub fn set_lyrics_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        self.lyrics_width = width;
        self.lyrics_expanded = false;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_returns_the_same_name_for_the_same_text() {
        let mut names = Names::default();
        let rock = names.intern("Rock");
        let jazz = names.intern("Jazz");
        assert_ne!(rock, jazz);
        assert_eq!(names.intern("Rock"), rock);
        assert_eq!(names.get(rock).as_ref(), "Rock");
        assert_eq!(names.get(jazz).as_ref(), "Jazz");
    }

    #[test]
    fn unknown_names_resolve_to_empty_text() {
        assert_eq!(Names::default().get(Name(7)).as_ref(), "");
    }
}
