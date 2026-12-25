//! The editions of a movie, for a library view that shows one card per
//! edition, and the overlaid poster of each.
//!
//! An edition's poster is the title's own overlay drawn from that edition's
//! files alone, as a Plex version's pushed poster is. Each size is drawn when
//! a client first asks for it, while the request waits, and kept in a small
//! memory cache, never on disk: few movies have several editions, and no
//! pass, purge or restore has to know about these copies.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use scryer_domain::User;
use tokio::sync::{OnceCell, Semaphore};

use super::fields::{
    OverlayMediaFacts, change_key_countdown, edition_token, input_hash, push_change_key,
    source_digest, template_version,
};
use super::ports::{
    PosterOverlayInputs, PosterOverlayState, PosterOverlayVariant, PosterOverlayVariantRequest,
};
use super::push_format::image_content_type;
use super::service::{
    AppPosterOverlayServices, OverlayPass, PageInputs, PosterOverlayImage, PosterOverlayImageRead,
};
use crate::{AppError, AppResult, AppUseCase};

/// Bytes of drawn edition posters kept: about a thousand at the size a grid
/// shows. The one asked for longest ago goes first. The memory is taken as
/// posters are drawn and held until they are replaced, so that a library
/// view opened again draws nothing.
const MAX_CACHED_EDITION_POSTER_BYTES: usize = 32 * 1024 * 1024;

/// What a poster not drawn yet counts for, so that entries nothing was drawn
/// for are bounded too: a little over what the size a grid shows takes.
const UNDRAWN_EDITION_POSTER_BYTES: usize = 48 * 1024;

/// Edition posters read and drawn at once. Each holds its title's original,
/// so a request past them waits before it reads one.
const EDITION_DRAWS_IN_FLIGHT: usize = 4;

/// One file of a movie that has several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovieVersionFile {
    pub title_id: String,
    pub media_file_id: String,
    pub edition: Option<String>,
    pub file_path: Option<String>,
}

/// One edition of a movie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleEdition {
    /// Identifies the edition within its title: its token, empty for the
    /// files that name no edition.
    pub key: String,
    /// The edition's name as its files give it; `None` for the files that
    /// name none.
    pub name: Option<String>,
    pub media_file_ids: Vec<String>,
}

/// The editions of one movie that has two or more, files that name none
/// counting as one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleEditions {
    pub title_id: String,
    pub editions: Vec<TitleEdition>,
}

/// The edition key a file belongs to, and the name it gives.
fn edition_of(facts: &OverlayMediaFacts) -> (String, Option<String>) {
    let name = facts.edition_name();
    let key = name.as_deref().map(edition_token).unwrap_or_default();
    // A name with no letter or digit a token keeps cannot be told from none.
    let name = name.filter(|_| !key.is_empty());
    (key, name)
}

/// Group files by title and edition, leaving out titles with one edition.
/// Editions are ordered by key, so files that name none come first.
pub(super) fn group_editions(files: Vec<MovieVersionFile>) -> Vec<TitleEditions> {
    let mut titles: BTreeMap<String, BTreeMap<String, TitleEdition>> = BTreeMap::new();
    for file in files {
        let (key, name) = edition_of(&OverlayMediaFacts {
            edition: file.edition,
            file_path: file.file_path,
            ..OverlayMediaFacts::default()
        });
        titles
            .entry(file.title_id)
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| TitleEdition {
                key,
                name,
                media_file_ids: Vec::new(),
            })
            .media_file_ids
            .push(file.media_file_id);
    }
    titles
        .into_iter()
        .filter(|(_, editions)| editions.len() >= 2)
        .map(|(title_id, editions)| TitleEditions {
            title_id,
            editions: editions.into_values().collect(),
        })
        .collect()
}

/// The files of one edition of a movie, or `None` when the title has no
/// such edition beside another: its own poster then shows it.
fn edition_files(inputs: &PosterOverlayInputs, key: &str) -> Option<Vec<OverlayMediaFacts>> {
    if !inputs.overlay_enabled || inputs.facet.as_deref() != Some("movie") {
        return None;
    }
    let (wanted, others): (Vec<_>, Vec<_>) = inputs
        .files
        .iter()
        .partition(|facts| edition_of(facts).0 == key);
    (!wanted.is_empty() && !others.is_empty()).then(|| wanted.into_iter().cloned().collect())
}

/// Identity of an edition's poster. The title overlay's own input hash
/// covers the original, the template and the countdown, and the edition's
/// fields cover its files.
fn edition_version(
    inputs: &PosterOverlayInputs,
    state: &PosterOverlayState,
    files: &[OverlayMediaFacts],
) -> Option<String> {
    let title_overlay = state.input_hash.as_deref()?;
    Some(input_hash(
        title_overlay,
        "edition",
        &inputs.fields_for(files).without_countdown(),
    ))
}

/// One size of one edition's drawn poster.
struct EditionPoster {
    bytes: Vec<u8>,
    content_type: &'static str,
}

type EditionPosterCell = Arc<OnceCell<EditionPoster>>;

/// Drawn edition posters by title, version and size, bounded by the bytes
/// they hold. Requests for one poster at once share a cell, so it is drawn
/// once.
pub(crate) struct EditionPosterCache {
    held: Mutex<HeldPosters>,
    draws: Semaphore,
}

impl Default for EditionPosterCache {
    fn default() -> Self {
        Self {
            held: Mutex::default(),
            draws: Semaphore::new(EDITION_DRAWS_IN_FLIGHT),
        }
    }
}

#[derive(Default)]
struct HeldPosters {
    posters: HashMap<Arc<str>, HeldPoster>,
    /// Keys by when they were last asked for.
    order: BTreeMap<u64, Arc<str>>,
    /// The latest use.
    clock: u64,
    bytes: usize,
}

struct HeldPoster {
    cell: EditionPosterCell,
    used: u64,
    bytes: usize,
}

impl HeldPosters {
    /// Drop the posters asked for longest ago until the rest fit, keeping
    /// the latest.
    fn trim(&mut self) {
        while self.bytes > MAX_CACHED_EDITION_POSTER_BYTES && self.order.len() > 1 {
            let Some((_, key)) = self.order.pop_first() else {
                return;
            };
            if let Some(dropped) = self.posters.remove(&key) {
                self.bytes = self.bytes.saturating_sub(dropped.bytes);
            }
        }
    }
}

impl EditionPosterCache {
    fn held(&self) -> std::sync::MutexGuard<'_, HeldPosters> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cell of the poster `key` names, now the latest asked for.
    fn cell(&self, key: &str) -> EditionPosterCell {
        let mut held = self.held();
        let held = &mut *held;
        held.clock += 1;
        if let Some(poster) = held.posters.get_mut(key) {
            if let Some(key) = held.order.remove(&poster.used) {
                held.order.insert(held.clock, key);
            }
            poster.used = held.clock;
            return poster.cell.clone();
        }
        let key: Arc<str> = key.into();
        let cell = EditionPosterCell::default();
        held.order.insert(held.clock, key.clone());
        held.posters.insert(
            key,
            HeldPoster {
                cell: cell.clone(),
                used: held.clock,
                bytes: UNDRAWN_EDITION_POSTER_BYTES,
            },
        );
        held.bytes += UNDRAWN_EDITION_POSTER_BYTES;
        held.trim();
        cell
    }

    /// Count the poster `key` names as the `bytes` it was drawn to.
    fn drawn(&self, key: &str, bytes: usize) {
        let mut held = self.held();
        let held = &mut *held;
        if let Some(poster) = held.posters.get_mut(key) {
            held.bytes = held.bytes.saturating_sub(poster.bytes) + bytes;
            poster.bytes = bytes;
            held.trim();
        }
    }
}

/// Why an edition's poster was not drawn. Neither is remembered.
enum NotDrawn {
    /// The title's own poster stands in.
    TitleStandsIn,
    Failed(AppError),
}

impl From<AppError> for NotDrawn {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

impl AppPosterOverlayServices {
    /// The overlaid poster of one edition of a movie. `None` when it has
    /// none of its own, and the title's poster stands in for it: the title
    /// serves no overlay, or has no such edition beside another.
    ///
    /// `pass` is asked for only when the poster has to be drawn.
    pub async fn edition_image_or_answer<A, F, Fut>(
        &self,
        title_id: &str,
        edition: &str,
        variant: &str,
        presented_url: Option<&str>,
        answer_current: &mut (dyn FnMut(&str) -> Option<A> + Send),
        pass: F,
    ) -> AppResult<Option<PosterOverlayImageRead<A>>>
    where
        A: Send,
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = AppResult<OverlayPass>> + Send,
    {
        let Some(variant) = PosterOverlayVariant::from_route(variant) else {
            return Ok(None);
        };
        if !self.may_serve_title_copies()
            || self
                .repository
                .active_output_hash(title_id, presented_url)
                .await?
                .is_none()
        {
            return Ok(None);
        }
        let title_ids = [title_id.to_string()];
        let Some(inputs) = self.repository.load_inputs(title_id).await? else {
            return Ok(None);
        };
        let Some(files) = edition_files(&inputs, edition) else {
            return Ok(None);
        };
        let states = self.repository.get_states(&title_ids).await?;
        let Some(version) = states
            .first()
            .and_then(|state| edition_version(&inputs, state, &files))
        else {
            return Ok(None);
        };
        let etag = |version: &str| format!("overlay:{version}");
        if let Some(answer) = answer_current(&etag(&version)) {
            return Ok(Some(PosterOverlayImageRead::Answered(answer)));
        }

        let key = format!("{title_id}:{version}:{}", variant.file_stem());
        let cell = self.edition_posters.cell(&key);
        let drawn = cell
            .get_or_try_init(|| async {
                let poster = self
                    .draw_edition(title_id, edition, variant, &version, pass)
                    .await?;
                self.edition_posters.drawn(&key, poster.bytes.len());
                Ok(poster)
            })
            .await;
        match drawn {
            Ok(poster) => Ok(Some(PosterOverlayImageRead::Image(PosterOverlayImage {
                bytes: poster.bytes.clone(),
                content_type: poster.content_type,
                etag: etag(&version),
            }))),
            Err(NotDrawn::TitleStandsIn) => Ok(None),
            Err(NotDrawn::Failed(error)) => Err(error),
        }
    }

    /// Draw one size of the poster `version` names. At most
    /// [`EDITION_DRAWS_IN_FLIGHT`] are read and drawn at once.
    async fn draw_edition<F, Fut>(
        &self,
        title_id: &str,
        edition: &str,
        variant: PosterOverlayVariant,
        version: &str,
        pass: F,
    ) -> Result<EditionPoster, NotDrawn>
    where
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = AppResult<OverlayPass>> + Send,
    {
        let _slot = self
            .edition_posters
            .draws
            .acquire()
            .await
            .map_err(|error| AppError::Repository(format!("edition poster: {error}")))?;
        let pass = pass().await?;
        if pass.excluded_facets.iter().any(|facet| facet == "movie") {
            return Err(NotDrawn::TitleStandsIn);
        }
        let original = self
            .engine
            .read_original(title_id)
            .await?
            .filter(|bytes| !self.engine.has_marker(bytes))
            .ok_or(NotDrawn::TitleStandsIn)?;
        let page = self.read_page(&[title_id.to_string()], &pass).await?;
        let (template_svg, countdown_svg, values) = self
            .edition_drawing(&page, title_id, edition, &pass, &original, version)
            .ok_or(NotDrawn::TitleStandsIn)?;
        let bytes = self
            .engine
            .render_variant(PosterOverlayVariantRequest {
                original,
                template_svg,
                countdown_svg,
                values,
                variant,
            })
            .await?;
        let content_type = image_content_type(&bytes).ok_or_else(|| {
            AppError::Repository("an edition poster is in no known image format".into())
        })?;
        Ok(EditionPoster {
            bytes,
            content_type,
        })
    }

    /// The template, countdown and values an edition's poster is drawn with.
    ///
    /// `None` when they are not the ones `version` names: the template, the
    /// countdown or the original moved on and the title's own overlay is
    /// still to be drawn again. A poster drawn now would be kept under the
    /// version of the earlier one, so the title's stands in until then.
    fn edition_drawing(
        &self,
        page: &PageInputs,
        title_id: &str,
        edition: &str,
        pass: &OverlayPass,
        original: &[u8],
        version: &str,
    ) -> Option<(String, Arc<str>, BTreeMap<&'static str, String>)> {
        let inputs = page.input(title_id)?;
        let state = page.states.get(title_id)?;
        let files = edition_files(inputs, edition)?;
        let countdown = pass.countdowns.for_inputs(Some(inputs));
        let template_svg = page.template_for(
            Some(inputs),
            self.engine.shipped_poster_template(),
            &countdown.svg,
        );
        let drawn_countdown = push_change_key("", inputs.countdown, &countdown.version);
        let current = edition_version(inputs, state, &files).as_deref() == Some(version)
            && state.template_version.as_deref() == Some(template_version(template_svg).as_str())
            && state.input_hash.as_deref().and_then(change_key_countdown)
                == change_key_countdown(&drawn_countdown)
            && state.original_hash.as_deref() == Some(source_digest(original).as_str());
        current.then(|| {
            (
                template_svg.to_string(),
                countdown.svg.clone(),
                inputs.fields_for(&files).template_values(),
            )
        })
    }
}

impl AppUseCase {
    /// The editions of each movie among `title_ids` that has two or more.
    /// Titles the actor cannot see, and titles with one edition, are absent.
    pub async fn list_title_editions(
        &self,
        actor: &User,
        title_ids: &[String],
    ) -> AppResult<Vec<TitleEditions>> {
        let Some(overlays) = self.poster_overlays() else {
            return Ok(Vec::new());
        };
        let title_ids = self
            .filter_title_ids_for_permission(
                actor,
                title_ids,
                scryer_domain::LibraryPermission::View,
            )
            .await?;
        Ok(group_editions(
            overlays
                .repository
                .list_movie_version_files(&title_ids)
                .await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(title: &str, id: &str, edition: Option<&str>, path: &str) -> MovieVersionFile {
        MovieVersionFile {
            title_id: title.into(),
            media_file_id: id.into(),
            edition: edition.map(str::to_string),
            file_path: Some(path.into()),
        }
    }

    #[test]
    fn files_group_by_edition_and_one_edition_is_not_listed() {
        let titles = group_editions(vec![
            // Two qualities of one cut, and a file that names no edition.
            file("a", "1", None, "/m/A {edition-Final Cut} 720p.mkv"),
            file("a", "2", Some("Final Cut"), "/m/A 1080p.mkv"),
            file("a", "3", None, "/m/A.mkv"),
            // Copies of the same edition, and copies that name none.
            file("b", "4", None, "/m/B {edition-IMAX}.mkv"),
            file("b", "5", None, "/m/B {edition-imax}.mp4"),
            file("c", "6", None, "/m/C.mkv"),
            file("c", "7", None, "/m/C.mp4"),
        ]);
        assert_eq!(
            titles,
            vec![TitleEditions {
                title_id: "a".into(),
                editions: vec![
                    TitleEdition {
                        key: String::new(),
                        name: None,
                        media_file_ids: vec!["3".into()],
                    },
                    TitleEdition {
                        key: "final_cut".into(),
                        name: Some("Final Cut".into()),
                        media_file_ids: vec!["1".into(), "2".into()],
                    },
                ],
            }]
        );
    }

    #[test]
    fn a_grid_of_posters_is_held_and_the_least_recently_asked_for_goes_first() {
        const DRAWN: usize = 40 * 1024;
        let cache = EditionPosterCache::default();
        let draw = |key: &str| {
            let cell = cache.cell(key);
            cache.drawn(key, DRAWN);
            cell
        };
        let first = draw("first");
        assert!(Arc::ptr_eq(&first, &cache.cell("first")));
        // Many screens of cards, asked for twice, are drawn once each.
        let grid: Vec<_> = (0..500).map(|index| draw(&format!("{index}"))).collect();
        for (index, cell) in grid.iter().enumerate() {
            assert!(Arc::ptr_eq(cell, &cache.cell(&format!("{index}"))));
        }

        // Asked for again, `first` outlives what was asked for before it.
        assert!(Arc::ptr_eq(&first, &cache.cell("first")));
        for index in 0..MAX_CACHED_EDITION_POSTER_BYTES / DRAWN - 1 {
            draw(&format!("other-{index}"));
        }
        assert!(Arc::ptr_eq(&first, &cache.cell("first")));
        let held = cache.held();
        assert!(!held.posters.contains_key("499"));
        assert!(held.bytes <= MAX_CACHED_EDITION_POSTER_BYTES);
        assert_eq!(held.posters.len(), held.order.len());
        assert_eq!(held.bytes, held.posters.len() * DRAWN);
    }

    #[test]
    fn posters_never_drawn_are_bounded_too() {
        let cache = EditionPosterCache::default();
        for index in 0..5_000 {
            cache.cell(&format!("{index}"));
        }
        assert_eq!(
            cache.held().posters.len(),
            MAX_CACHED_EDITION_POSTER_BYTES / UNDRAWN_EDITION_POSTER_BYTES
        );
        // One larger than all the room there is stays until another comes.
        cache.drawn("4999", MAX_CACHED_EDITION_POSTER_BYTES + 1);
        assert_eq!(cache.held().posters.len(), 1);
        cache.cell("next");
        assert_eq!(cache.held().posters.len(), 1);
        assert!(cache.held().posters.contains_key("next"));
    }
}
