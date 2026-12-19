//! The tag editor: change the tags of one song or many at once.
//!
//! Fields the songs agree on show their value; fields they disagree on start
//! empty, marked "Multiple values", and are left alone unless typed into. The
//! values are read from the files themselves, not the library, which fills in
//! fallbacks such as "Unknown Artist" that are not in the tags.

// Rust guideline compliant 2026-10-09

use std::{io::Cursor, path::PathBuf, sync::Arc};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription,
    Task, WeakEntity, Window,
    component::input::{InputEvent, InputState},
    div, img, px,
};
use overture_library::{
    TrackId, folder_cover,
    tag_edit::{Change, TagEdit, TagValues, read_values},
};

use crate::{
    assets::Icon,
    components::{
        artwork::cover_with,
        controls::switch,
        dialog::{self, Tone, button, card, close, escape_closes, field},
    },
    covers::{Quality, track_cover},
    store::Store,
    theme::{Palette, palette},
    tokens::{RADIUS_COVER, TEXT_SMALL},
};

/// Width of the editor card.
const WIDTH: f32 = 720.0;
/// Edge of the cover preview.
const COVER_EDGE: f32 = 148.0;
/// Tallest the fields grow before they scroll.
const BODY_HEIGHT: f32 = 520.0;
/// Shown in a field the songs disagree on.
const MIXED: &str = "Multiple values";
/// Largest cover image accepted, in bytes; bigger art bloats every file it is embedded in.
const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;

/// A field of the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Genre,
    Composer,
    Year,
    Track,
    Disc,
    Comment,
}

impl Field {
    /// Every field, in the order they are laid out.
    const ALL: [Self; 10] = [
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::AlbumArtist,
        Self::Genre,
        Self::Composer,
        Self::Year,
        Self::Track,
        Self::Disc,
        Self::Comment,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::AlbumArtist => "Album artist",
            Self::Genre => "Genre",
            Self::Composer => "Composer",
            Self::Year => "Year",
            Self::Track => "Track",
            Self::Disc => "Disc",
            Self::Comment => "Comment",
        }
    }

    /// The value of this field in `values`, as text; empty when unset.
    fn text(self, values: &TagValues) -> String {
        let number = |value: Option<u32>| value.map(|value| value.to_string()).unwrap_or_default();
        match self {
            Self::Title => values.title.clone(),
            Self::Artist => values.artist.clone(),
            Self::Album => values.album.clone(),
            Self::AlbumArtist => values.album_artist.clone(),
            Self::Genre => values.genre.clone(),
            Self::Composer => values.composer.clone(),
            Self::Comment => values.comment.clone(),
            Self::Year => number(values.year.map(u32::from)),
            Self::Track => number(values.track_no),
            Self::Disc => number(values.disc_no),
        }
    }

    /// Hint shown in an empty field the songs agree on.
    fn placeholder(self) -> &'static str {
        match self {
            Self::Artist | Self::AlbumArtist | Self::Genre | Self::Composer => {
                "Separate several with ;"
            }
            _ => "",
        }
    }
}

/// One field's input and the value every song shares, or `None` when they differ.
struct FieldInput {
    field: Field,
    input: Entity<InputState>,
    common: Option<String>,
}

/// The fields once the files have been read.
struct Loaded {
    fields: Vec<FieldInput>,
    /// Whether any of the files has embedded art.
    any_picture: bool,
    /// An image beside the first song that is shown instead of embedded art.
    folder_cover: Option<PathBuf>,
}

/// A new cover chosen for the songs.
struct NewCover {
    bytes: Arc<[u8]>,
    preview: Arc<Image>,
    name: SharedString,
}

/// What happens to the embedded art.
enum CoverChoice {
    Keep,
    Remove,
    Replace(NewCover),
}

/// Edits the tags of a set of songs.
pub struct TagEditor {
    store: Entity<Store>,
    /// The songs being edited, in the order they were listed.
    ids: Vec<TrackId>,
    paths: Vec<PathBuf>,
    /// Songs left out because they are streamed or CUE segments.
    skipped: usize,
    /// Songs left out because their files could not be read.
    unreadable: usize,
    loaded: Option<Loaded>,
    cover: CoverChoice,
    number_in_order: bool,
    error: Option<SharedString>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _load: Task<()>,
}

impl std::fmt::Debug for TagEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TagEditor")
            .field("songs", &self.ids.len())
            .finish_non_exhaustive()
    }
}

impl TagEditor {
    /// Opens the editor for `ids`, in their listed order.
    pub fn open(store: &Entity<Store>, ids: &[TrackId], window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self::new(store.clone(), ids, window, cx));
        dialog::open(dialog, cx);
    }

    fn new(
        store: Entity<Store>,
        ids: &[TrackId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editable, paths): (Vec<TrackId>, Vec<PathBuf>) = {
            let store = store.read(cx);
            ids.iter()
                .filter(|&&id| store.tags_editable(id))
                .filter_map(|&id| Some((id, store.library.track(id)?.path.clone())))
                .unzip()
        };
        let skipped = ids.len() - editable.len();
        let reading = paths.clone();
        let load = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let values = cx
                .background_executor()
                .spawn(async move {
                    let folder = reading.first().and_then(|path| folder_cover(path));
                    let values: Vec<Option<TagValues>> =
                        reading.iter().map(|path| read_values(path).ok()).collect();
                    (values, folder)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.populate(values.0, values.1, window, cx)
            })
            .ok();
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            store,
            ids: editable,
            paths,
            skipped,
            unreadable: 0,
            loaded: None,
            cover: CoverChoice::Keep,
            number_in_order: false,
            error: None,
            focus,
            _subscriptions: Vec::new(),
            _load: load,
        }
    }

    /// Fills the fields from the values read; files that could not be read are left out.
    fn populate(
        &mut self,
        values: Vec<Option<TagValues>>,
        folder_cover: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ids = Vec::new();
        let mut paths = Vec::new();
        let mut read = Vec::new();
        for ((id, path), values) in self.ids.iter().zip(&self.paths).zip(values) {
            if let Some(values) = values {
                ids.push(*id);
                paths.push(path.clone());
                read.push(values);
            }
        }
        self.unreadable = self.ids.len() - ids.len();
        self.ids = ids;
        self.paths = paths;
        let mut fields = Vec::new();
        for field in Field::ALL {
            let common = common(read.iter().map(|values| field.text(values)));
            let placeholder = if common.is_some() {
                field.placeholder()
            } else {
                MIXED
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(common.clone().unwrap_or_default())
            });
            self._subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            fields.push(FieldInput {
                field,
                input,
                common,
            });
        }
        if let Some(first) = fields.first() {
            first.input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.loaded = Some(Loaded {
            fields,
            any_picture: read.iter().any(|values| values.has_picture),
            folder_cover,
        });
        cx.notify();
    }

    /// Asks for an image to embed as the front cover.
    fn choose_cover(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose cover".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let Ok(Ok(Some(mut paths))) = prompt.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            let loaded = cx
                .background_executor()
                .spawn(async move { load_cover_image(&path) })
                .await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(cover) => {
                        this.cover = CoverChoice::Replace(cover);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The edit of every song, or why the fields are not valid.
    fn edits(&self, cx: &App) -> Result<Vec<(TrackId, TagEdit)>, String> {
        let Some(loaded) = &self.loaded else {
            return Ok(Vec::new());
        };
        let mut edit = TagEdit::default();
        for field in &loaded.fields {
            let value = field.input.read(cx).value().trim().to_owned();
            let change = change(field.common.as_deref(), value);
            match field.field {
                Field::Title => edit.title = change,
                Field::Artist => edit.artist = change,
                Field::Album => edit.album = change,
                Field::AlbumArtist => edit.album_artist = change,
                Field::Genre => edit.genre = change,
                Field::Composer => edit.composer = change,
                Field::Comment => edit.comment = change,
                Field::Year => edit.year = number(change, "Year")?,
                Field::Track => edit.track_no = number(change, "Track")?,
                Field::Disc => edit.disc_no = number(change, "Disc")?,
            }
        }
        edit.cover = match &self.cover {
            CoverChoice::Keep => Change::Keep,
            CoverChoice::Remove => Change::Clear,
            CoverChoice::Replace(cover) => Change::Set(Arc::clone(&cover.bytes)),
        };
        let numbered = self.number_in_order && self.ids.len() > 1;
        Ok(self
            .ids
            .iter()
            .enumerate()
            .map(|(position, &id)| {
                let mut edit = edit.clone();
                if numbered {
                    edit.track_no = Change::Set(u32::try_from(position + 1).unwrap_or(u32::MAX));
                }
                (id, edit)
            })
            .collect())
    }

    /// Writes the edits in the background and closes, or shows why they are invalid.
    fn save(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() {
            return;
        }
        match self.edits(cx) {
            Ok(edits) => {
                if edits.iter().any(|(_, edit)| !edit.is_empty()) {
                    self.store
                        .update(cx, |store, cx| store.save_tags(edits, cx));
                }
                close(cx);
            }
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    /// The cover preview and its buttons.
    fn cover_column(
        &self,
        loaded: &Loaded,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let preview = match &self.cover {
            CoverChoice::Replace(cover) => img(Arc::clone(&cover.preview))
                .size(px(COVER_EDGE))
                .flex_none()
                .rounded(px(RADIUS_COVER))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            CoverChoice::Remove => cover_with(None, Icon::Album, COVER_EDGE, RADIUS_COVER, palette),
            CoverChoice::Keep => {
                let store = self.store.read(cx);
                let library = Arc::clone(&store.library);
                let image = self
                    .ids
                    .first()
                    .and_then(|&id| library.index_of(id))
                    .and_then(|index| {
                        track_cover(
                            &library,
                            index,
                            Quality::fit(COVER_EDGE, window),
                            window,
                            cx,
                        )
                    });
                cover_with(image, Icon::Album, COVER_EDGE, RADIUS_COVER, palette)
            }
        };
        let caption = match &self.cover {
            CoverChoice::Keep => None,
            CoverChoice::Remove => Some(SharedString::new_static("Embedded art will be removed")),
            CoverChoice::Replace(cover) => Some(cover.name.clone()),
        };
        let this = cx.entity().downgrade();
        let mut buttons = vec![
            button("tags-cover-choose", "Choose\u{2026}", Tone::Quiet, palette)
                .justify_center()
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        this.update(cx, |this, cx| this.choose_cover(cx)).ok();
                    }
                })
                .into_any_element(),
        ];
        if matches!(self.cover, CoverChoice::Keep) {
            if loaded.any_picture {
                buttons.push(
                    button("tags-cover-remove", "Remove", Tone::Quiet, palette)
                        .justify_center()
                        .on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.cover = CoverChoice::Remove;
                                cx.notify();
                            })
                            .ok();
                        })
                        .into_any_element(),
                );
            }
        } else {
            buttons.push(
                button("tags-cover-keep", "Keep current", Tone::Quiet, palette)
                    .justify_center()
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.cover = CoverChoice::Keep;
                            cx.notify();
                        })
                        .ok();
                    })
                    .into_any_element(),
            );
        }
        let note = loaded
            .folder_cover
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| {
                small(
                    format!(
                        "{} in the album folder is shown for songs without embedded art.",
                        name.to_string_lossy()
                    ),
                    palette.fg3,
                )
            });
        div()
            .w(px(COVER_EDGE))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(preview)
            .children(caption.map(|caption| small(caption, palette.fg2).truncate()))
            .children(buttons)
            .children(note)
            .into_any_element()
    }

    /// The fields, laid out in rows.
    fn field_grid(&self, loaded: &Loaded, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let input = |which: Field| {
            loaded
                .fields
                .iter()
                .find(|field| field.field == which)
                .map(|field| field_box(which, &field.input, palette))
        };
        let pair = |fields: &[Field]| {
            div()
                .flex()
                .gap(px(12.0))
                .children(fields.iter().filter_map(|&field| input(field)))
        };
        let mut grid = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(pair(&[Field::Title]))
            .child(pair(&[Field::Artist]))
            .child(pair(&[Field::Album]))
            .child(pair(&[Field::AlbumArtist]))
            .child(pair(&[Field::Genre, Field::Composer]))
            .child(pair(&[Field::Year, Field::Track, Field::Disc]))
            .child(pair(&[Field::Comment]));
        if self.ids.len() > 1 {
            let this = cx.entity().downgrade();
            grid = grid.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(small(
                        format!("Number tracks 1\u{2013}{} in list order", self.ids.len()),
                        palette.fg2,
                    ))
                    .child(switch(
                        "tags-number",
                        self.number_in_order,
                        palette,
                        move |cx| {
                            this.update(cx, |this, cx| {
                                this.number_in_order = !this.number_in_order;
                                cx.notify();
                            })
                            .ok();
                        },
                    )),
            );
        }
        grid.into_any_element()
    }
}

/// A labeled field taking its share of a row.
fn field_box(which: Field, input: &Entity<InputState>, palette: &Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .child(field(which.label(), input, palette))
}

/// A line of small text.
fn small(text: impl Into<SharedString>, color: gpui::Hsla) -> gpui::Div {
    div()
        .text_size(crate::layout::font(TEXT_SMALL))
        .text_color(color)
        .child(text.into())
}

/// The value every item shares, or `None` when they differ or there are none.
fn common(mut values: impl Iterator<Item = String>) -> Option<String> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

/// What typing `value` into a field whose songs shared `common` asks for.
fn change(common: Option<&str>, value: String) -> Change<String> {
    match common {
        None if value.is_empty() => Change::Keep,
        Some(common) if common == value => Change::Keep,
        _ if value.is_empty() => Change::Clear,
        _ => Change::Set(value),
    }
}

/// `change` read as a positive whole number for the field named `label`.
fn number<T: std::str::FromStr + PartialEq + Default>(
    change: Change<String>,
    label: &str,
) -> Result<Change<T>, String> {
    match change {
        Change::Keep => Ok(Change::Keep),
        Change::Clear => Ok(Change::Clear),
        Change::Set(text) => match text.parse::<T>() {
            Ok(value) if value != T::default() => Ok(Change::Set(value)),
            _ => Err(format!("{label} must be a whole number above zero.")),
        },
    }
}

/// Reads the image at `path` as a cover, checking it is a JPEG or PNG every tag format can hold.
fn load_cover_image(path: &std::path::Path) -> Result<NewCover, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("Cannot read the image: {error}."))?;
    if bytes.len() > MAX_COVER_BYTES {
        return Err("The image is larger than 16 MB; choose a smaller one.".to_owned());
    }
    let format = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Jpeg) => ImageFormat::Jpeg,
        Ok(image::ImageFormat::Png) => ImageFormat::Png,
        _ => return Err("Choose a JPEG or PNG image.".to_owned()),
    };
    image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .ok_or_else(|| "The image could not be read.".to_owned())?;
    let name = path
        .file_name()
        .map(|name| SharedString::from(name.to_string_lossy().into_owned()))
        .unwrap_or_default();
    Ok(NewCover {
        bytes: Arc::from(bytes.as_slice()),
        preview: Arc::new(Image::from_bytes(format, bytes)),
        name,
    })
}

impl Render for TagEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let count = self.ids.len();
        let title = match count {
            0 | 1 => "Edit tags".to_owned(),
            count => format!("Edit tags of {count} songs"),
        };
        let mut notes = Vec::new();
        if count == 1
            && let Some(path) = self.paths.first()
        {
            notes.push(small(path.display().to_string(), palette.fg3).truncate());
        }
        if self.skipped > 0 {
            notes.push(small(
                match self.skipped {
                    1 => "1 song is left out: only local files that are not CUE tracks can be edited."
                        .to_owned(),
                    skipped => format!(
                        "{skipped} songs are left out: only local files that are not CUE tracks can be edited."
                    ),
                },
                palette.fg3,
            ));
        }
        if self.unreadable > 0 {
            notes.push(small(
                match self.unreadable {
                    1 => "1 file could not be read and is left out.".to_owned(),
                    unreadable => format!("{unreadable} files could not be read and are left out."),
                },
                palette.err,
            ));
        }
        if let Some(error) = &self.error {
            notes.push(small(error.clone(), palette.err));
        }
        let loaded = self.loaded.take();
        let body = match &loaded {
            _ if count == 0 => div().into_any_element(),
            None => small("Reading tags\u{2026}", palette.fg2).into_any_element(),
            Some(loaded) => div()
                .id("tags-body")
                .max_h(px(BODY_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .gap(px(20.0))
                .child(self.cover_column(loaded, &palette, window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.field_grid(loaded, &palette, cx)),
                )
                .into_any_element(),
        };
        let ready = loaded.is_some() && count > 0;
        self.loaded = loaded;
        let mut buttons = vec![
            button("tags-cancel", "Cancel", Tone::Quiet, &palette)
                .on_click(|_, _, cx| close(cx))
                .into_any_element(),
        ];
        if ready {
            buttons.push(
                button("tags-save", "Save", Tone::Primary, &palette)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
                    .into_any_element(),
            );
        }
        let content = div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(notes)
            .child(body);
        div()
            .track_focus(&self.focus)
            .on_key_down(escape_closes)
            .child(card(title, content, buttons, &palette).w(px(WIDTH)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_values_are_found() {
        assert_eq!(
            common(["a".to_owned(), "a".to_owned()].into_iter()),
            Some("a".to_owned())
        );
        assert_eq!(common(["a".to_owned(), "b".to_owned()].into_iter()), None);
        assert_eq!(common(std::iter::empty()), None);
    }

    #[test]
    fn untouched_mixed_fields_are_kept() {
        assert_eq!(change(None, String::new()), Change::Keep);
        assert_eq!(change(None, "x".to_owned()), Change::Set("x".to_owned()));
        assert_eq!(change(Some("x"), "x".to_owned()), Change::Keep);
        assert_eq!(change(Some("x"), String::new()), Change::Clear);
        assert_eq!(change(Some(""), String::new()), Change::Keep);
    }

    #[test]
    fn numbers_must_be_positive() {
        assert_eq!(
            number::<u32>(Change::Set("7".to_owned()), "Track"),
            Ok(Change::Set(7))
        );
        assert!(number::<u32>(Change::Set("0".to_owned()), "Track").is_err());
        assert!(number::<u16>(Change::Set("19x9".to_owned()), "Year").is_err());
        assert_eq!(number::<u16>(Change::Clear, "Year"), Ok(Change::Clear));
    }
}
