//! The editions of a movie, for a library view that shows one card per
//! edition, and the overlaid poster of each.
//!
//! An edition's poster is the title's own overlay drawn from that edition's
//! files alone, as a Plex version's pushed poster is. It is drawn when a
//! client first asks for it and kept in a small memory cache, never on disk:
//! few movies have several editions, and no pass, purge or restore has to
//! know about these copies.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use scryer_domain::User;
use tokio::sync::OnceCell;

use super::fields::{
    OverlayMediaFacts, change_key_countdown, edition_token, input_hash, push_change_key,
    source_digest, template_version,
};
use super::ports::{
    PosterOverlayInputs, PosterOverlayRenderRequest, PosterOverlayState, PosterOverlayVariant,
};
use super::service::{
    AppPosterOverlayServices, OverlayPass, PageInputs, PosterOverlayImage, PosterOverlayImageRead,
};
use crate::{AppResult, AppUseCase};

/// Edition posters kept drawn, each about a quarter of a megabyte with its
/// smaller sizes. The one asked for longest ago goes first.
const MAX_CACHED_EDITION_POSTERS: usize = 64;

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

/// One edition's drawn poster in every size the image routes serve.
pub(super) struct EditionPoster {
    version: String,
    variants: HashMap<&'static str, Vec<u8>>,
}

type EditionPosterCell = Arc<OnceCell<EditionPoster>>;

/// Drawn edition posters by title and version, oldest use first. Requests
/// for one poster at once share a cell, so it is drawn once.
#[derive(Default)]
pub(crate) struct EditionPosterCache(Mutex<VecDeque<(String, EditionPosterCell)>>);

impl EditionPosterCache {
    fn cell(&self, key: String) -> EditionPosterCell {
        let mut entries = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = match entries.iter().position(|(held, _)| *held == key) {
            Some(index) => entries.remove(index).map(|(_, cell)| cell),
            None => None,
        }
        .unwrap_or_default();
        entries.push_back((key, cell.clone()));
        while entries.len() > MAX_CACHED_EDITION_POSTERS {
            entries.pop_front();
        }
        cell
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

        let cell = self.edition_posters.cell(format!("{title_id}:{version}"));
        let poster = match cell.get() {
            Some(poster) => poster,
            None => {
                let pass = pass().await?;
                if pass.excluded_facets.iter().any(|facet| facet == "movie") {
                    return Ok(None);
                }
                let Some(original) = self
                    .engine
                    .read_original(title_id)
                    .await?
                    .filter(|bytes| !self.engine.has_marker(bytes))
                else {
                    return Ok(None);
                };
                let page = self.read_page(&title_ids, &pass).await?;
                let Some((template_svg, countdown_svg, values)) =
                    self.edition_drawing(&page, title_id, edition, &pass, &original, &version)
                else {
                    return Ok(None);
                };
                cell.get_or_try_init(|| async {
                    let rendered = self
                        .engine
                        .render(PosterOverlayRenderRequest {
                            original,
                            template_svg,
                            countdown_svg,
                            values,
                            keep_push_base: false,
                        })
                        .await?;
                    Ok::<_, crate::AppError>(EditionPoster {
                        version,
                        variants: rendered
                            .variants
                            .into_iter()
                            .map(|(variant, bytes)| (variant.file_stem(), bytes))
                            .collect(),
                    })
                })
                .await?
            }
        };
        Ok(poster.variants.get(variant.file_stem()).map(|bytes| {
            PosterOverlayImageRead::Image(PosterOverlayImage {
                bytes: bytes.clone(),
                content_type: crate::ImageFormat::Avif.content_type(),
                etag: etag(&poster.version),
            })
        }))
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
    fn drawn_posters_are_shared_and_the_least_recently_asked_for_goes_first() {
        let cache = EditionPosterCache::default();
        let first = cache.cell("first".into());
        assert!(Arc::ptr_eq(&first, &cache.cell("first".into())));
        for index in 0..MAX_CACHED_EDITION_POSTERS - 1 {
            cache.cell(format!("other-{index}"));
        }
        // Asked for again, so it outlives the next one in.
        assert!(Arc::ptr_eq(&first, &cache.cell("first".into())));
        let other = cache.cell("other-1".into());
        cache.cell("one more".into());
        assert!(Arc::ptr_eq(&first, &cache.cell("first".into())));
        assert!(Arc::ptr_eq(&other, &cache.cell("other-1".into())));
        assert_eq!(cache.0.lock().unwrap().len(), MAX_CACHED_EDITION_POSTERS);
        assert!(
            !cache
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|(key, _)| key == "other-0")
        );
    }
}
