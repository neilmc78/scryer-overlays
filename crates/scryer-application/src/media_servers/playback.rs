use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};

use scryer_domain::{
    ExternalAccountStatus, MediaServerConnection, MediaServerPlaybackEntityKind,
    MediaServerPlaybackItem, MediaServerProvider, User,
};

use super::*;
use crate::MediaServerTitleVersion;

const PLEX_WEB_APP_URL: &str = "https://app.plex.tv/desktop";

/// An authorized, provider-native link to a catalog item on a linked media server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaServerPlaybackLink {
    pub connection_id: String,
    pub display_name: String,
    pub provider: MediaServerProvider,
    pub href: String,
    /// Set when the server keeps an item per edition of the movie: the key of
    /// the edition this link opens, as [`crate::overlays::TitleEdition::key`]
    /// has it, empty for the item that names none.
    pub edition_key: Option<String>,
    /// The edition's name as the server shows it.
    pub edition_name: Option<String>,
}

impl AppUseCase {
    /// List playback links for an exact, previously verified provider item.
    ///
    /// This deliberately has no provider search fallback: a link is returned only
    /// when the current user actively linked the exact configured connection and
    /// a catalog scan persisted a matching opaque provider item ID.
    pub async fn media_server_playback_links(
        &self,
        actor: &User,
        entity_kind: MediaServerPlaybackEntityKind,
        entity_id: &str,
    ) -> AppResult<Vec<MediaServerPlaybackLink>> {
        match entity_kind {
            MediaServerPlaybackEntityKind::Title => {
                self.get_title(actor, entity_id).await?.ok_or_else(|| {
                    AppError::not_found_reason(
                        crate::error_reasons::catalog::TITLE_NOT_FOUND,
                        format!("title {entity_id}"),
                    )
                })?;
            }
            MediaServerPlaybackEntityKind::Episode => {
                self.get_episode(actor, entity_id).await?.ok_or_else(|| {
                    AppError::not_found_reason(
                        crate::error_reasons::media_servers::EPISODE_NOT_FOUND,
                        format!("episode {entity_id}"),
                    )
                })?;
            }
            // A season row only names the provider's season item; seasons
            // have no playback link of their own.
            MediaServerPlaybackEntityKind::Season => return Ok(Vec::new()),
        }

        let key = (entity_kind, entity_id.to_string());
        let version_titles = match entity_kind {
            MediaServerPlaybackEntityKind::Title => std::slice::from_ref(&key.1),
            MediaServerPlaybackEntityKind::Episode | MediaServerPlaybackEntityKind::Season => &[],
        };
        let mut links_by_entity = self
            .playback_links_for_entities(actor, std::slice::from_ref(&key), version_titles)
            .await?;
        Ok(links_by_entity.remove(&key).unwrap_or_default())
    }

    /// Resolve links for entities that were already authorized by the calling use case.
    ///
    /// These are the links of single items only: a movie the server keeps an
    /// item per edition of offers them where it is shown by itself, through
    /// [`Self::media_server_playback_links`].
    pub async fn media_server_playback_links_for_authorized_entities(
        &self,
        actor: &User,
        entities: &[(MediaServerPlaybackEntityKind, String)],
    ) -> AppResult<HashMap<(MediaServerPlaybackEntityKind, String), Vec<MediaServerPlaybackLink>>>
    {
        self.playback_links_for_entities(actor, entities, &[]).await
    }

    /// The links of `entities`, with one per edition for those of
    /// `version_titles` that a server keeps several items of.
    async fn playback_links_for_entities(
        &self,
        actor: &User,
        entities: &[(MediaServerPlaybackEntityKind, String)],
        version_titles: &[String],
    ) -> AppResult<HashMap<(MediaServerPlaybackEntityKind, String), Vec<MediaServerPlaybackLink>>>
    {
        let entities = entities
            .iter()
            .filter(|(_, entity_id)| !entity_id.trim().is_empty())
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if entities.is_empty() {
            return Ok(HashMap::new());
        }

        // A caller with no linked account has no link to show, so the
        // mappings are read only once one is known.
        let active_account_connections = self
            .services
            .identity
            .external_accounts
            .list_by_user_id(&actor.id)
            .await?
            .into_iter()
            .filter(|account| account.status == ExternalAccountStatus::Active)
            .map(|account| (account.connection_id, account.provider))
            .collect::<HashSet<_>>();
        if active_account_connections.is_empty() {
            return Ok(HashMap::new());
        }

        let mappings = self
            .services
            .integrations
            .media_server_connections
            .list_playback_items_for_entities(&entities)
            .await?;
        let versions = if version_titles.is_empty() {
            Vec::new()
        } else {
            self.services
                .integrations
                .media_server_connections
                .list_title_versions(version_titles)
                .await?
        };
        if mappings.is_empty() && versions.is_empty() {
            return Ok(HashMap::new());
        }

        let connections = self
            .services
            .integrations
            .media_server_connections
            .list(None)
            .await?
            .into_iter()
            .map(|connection| (connection.id.clone(), connection))
            .collect::<HashMap<_, _>>();

        Ok(links_by_entity(
            mappings,
            versions,
            &connections,
            &active_account_connections,
        ))
    }
}

/// The links of every mapped entity, by server name. A movie the server keeps
/// an item per edition of links to each of them.
fn links_by_entity(
    mappings: Vec<MediaServerPlaybackItem>,
    versions: Vec<MediaServerTitleVersion>,
    connections: &HashMap<String, MediaServerConnection>,
    active_accounts: &HashSet<(String, scryer_domain::ExternalAccountProvider)>,
) -> HashMap<(MediaServerPlaybackEntityKind, String), Vec<MediaServerPlaybackLink>> {
    let mut links_by_entity =
        HashMap::<(MediaServerPlaybackEntityKind, String), Vec<MediaServerPlaybackLink>>::new();
    let link_to = |connection_id: &str, provider_item_id: &str| {
        let connection = connections.get(connection_id)?;
        if !is_eligible_playback_connection(connection, active_accounts) {
            return None;
        }
        Some(MediaServerPlaybackLink {
            connection_id: connection.id.clone(),
            display_name: connection.display_name.clone(),
            provider: connection.provider.clone(),
            href: playback_href(connection, provider_item_id)?,
            edition_key: None,
            edition_name: None,
        })
    };
    // A movie the server keeps several items of links to each, not to the
    // one an incremental scan may have matched since.
    let versions = one_version_per_edition(versions);
    let with_versions = versions
        .iter()
        .map(|(_, version)| (version.connection_id.as_str(), version.title_id.as_str()))
        .collect::<HashSet<_>>();
    for (edition_key, version) in &versions {
        let Some(link) = link_to(&version.connection_id, &version.provider_item_id) else {
            continue;
        };
        links_by_entity
            .entry((
                MediaServerPlaybackEntityKind::Title,
                version.title_id.clone(),
            ))
            .or_default()
            .push(MediaServerPlaybackLink {
                edition_key: Some(edition_key.clone()),
                edition_name: version.edition.clone().filter(|_| !edition_key.is_empty()),
                ..link
            });
    }
    for mapping in mappings {
        if mapping.entity_kind == MediaServerPlaybackEntityKind::Title
            && with_versions.contains(&(mapping.connection_id.as_str(), mapping.entity_id.as_str()))
        {
            continue;
        }
        let Some(link) = link_to(&mapping.connection_id, &mapping.provider_item_id) else {
            continue;
        };
        links_by_entity
            .entry((mapping.entity_kind, mapping.entity_id))
            .or_default()
            .push(link);
    }
    for links in links_by_entity.values_mut() {
        links.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.connection_id.cmp(&right.connection_id))
                .then_with(|| left.edition_key.cmp(&right.edition_key))
        });
    }
    links_by_entity
}

/// The versions to link to, each with its edition's key: one per movie,
/// connection and edition. Two copies of one edition, such as the same cut in
/// two Plex libraries, are told apart by nothing a link could show, so the
/// lowest item id stands for them.
fn one_version_per_edition(
    versions: Vec<MediaServerTitleVersion>,
) -> Vec<(String, MediaServerTitleVersion)> {
    let mut kept = BTreeMap::<(String, String, String), MediaServerTitleVersion>::new();
    for version in versions {
        let key = version
            .edition
            .as_deref()
            .map(crate::overlays::edition_token)
            .unwrap_or_default();
        let slot = (version.connection_id.clone(), version.title_id.clone(), key);
        match kept.entry(slot) {
            Entry::Vacant(entry) => {
                entry.insert(version);
            }
            Entry::Occupied(mut entry) => {
                let id = |version: &MediaServerTitleVersion| {
                    (
                        version.provider_item_id.len(),
                        version.provider_item_id.clone(),
                    )
                };
                if id(&version) < id(entry.get()) {
                    entry.insert(version);
                }
            }
        }
    }
    kept.into_iter()
        .map(|((_, _, key), version)| (key, version))
        .collect()
}

fn is_eligible_playback_connection(
    connection: &MediaServerConnection,
    active_accounts: &HashSet<(String, scryer_domain::ExternalAccountProvider)>,
) -> bool {
    connection.enabled
        && connection
            .provider
            .external_account_provider()
            .is_some_and(|provider| active_accounts.contains(&(connection.id.clone(), provider)))
}

fn playback_href(connection: &MediaServerConnection, provider_item_id: &str) -> Option<String> {
    let item_id = provider_item_id.trim();
    if item_id.is_empty() {
        return None;
    }
    match &connection.provider {
        MediaServerProvider::Jellyfin => {
            let base_url = connection.external_url.as_deref()?.trim_end_matches('/');
            Some(format!(
                "{base_url}/web/index.html#!/details?id={}&context=home",
                percent_encode(item_id)
            ))
        }
        MediaServerProvider::Emby => {
            let base_url = connection.external_url.as_deref()?.trim_end_matches('/');
            Some(format!(
                "{base_url}/web/index.html#!/item?id={}&context=home",
                percent_encode(item_id)
            ))
        }
        MediaServerProvider::Plex => {
            let machine_id = connection.machine_id.as_deref()?.trim();
            if machine_id.is_empty() {
                return None;
            }
            let key = format!("/library/metadata/{item_id}");
            Some(format!(
                "{PLEX_WEB_APP_URL}/#!/server/{}/details?key={}",
                percent_encode(machine_id),
                percent_encode(&key)
            ))
        }
    }
}

fn percent_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use scryer_domain::{
        AppPermissionMask, MediaServerConnection, MediaServerDefaultLibraryGrant,
        MediaServerPathMapping,
    };

    use super::*;

    fn connection(provider: MediaServerProvider) -> MediaServerConnection {
        MediaServerConnection {
            id: "connection-1".into(),
            provider,
            display_name: "Home".into(),
            base_url: "http://api.example.test".into(),
            external_url: Some("https://watch.example.test".into()),
            enabled: true,
            login_enabled: true,
            linking_enabled: true,
            auto_add_enabled: false,
            default_app_permissions: AppPermissionMask::NONE,
            default_library_grants: Vec::<MediaServerDefaultLibraryGrant>::new(),
            machine_id: Some("machine-1".into()),
            api_key: None,
            emby_server_id: None,
            emby_connect_enabled: false,
            silo_api_url: None,
            silo_server_id: None,
            path_mappings: Vec::<MediaServerPathMapping>::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn builds_jellyfin_and_emby_item_urls_from_external_url() {
        assert_eq!(
            playback_href(&connection(MediaServerProvider::Jellyfin), "item-1"),
            Some(
                "https://watch.example.test/web/index.html#!/details?id=item-1&context=home".into()
            )
        );
        assert_eq!(
            playback_href(&connection(MediaServerProvider::Emby), "item-1"),
            Some("https://watch.example.test/web/index.html#!/item?id=item-1&context=home".into())
        );
    }

    #[test]
    fn builds_plex_web_app_url_with_opaque_rating_key() {
        assert_eq!(
            playback_href(&connection(MediaServerProvider::Plex), "123"),
            Some("https://app.plex.tv/desktop/#!/server/machine-1/details?key=%2Flibrary%2Fmetadata%2F123".into())
        );
    }

    #[test]
    fn jellyfin_and_emby_require_external_url() {
        let mut connection = connection(MediaServerProvider::Jellyfin);
        connection.external_url = None;
        assert_eq!(playback_href(&connection, "item-1"), None);
    }

    #[test]
    fn playback_requires_an_active_account_for_the_exact_enabled_connection() {
        let mut connection = connection(MediaServerProvider::Jellyfin);
        let active_accounts = HashSet::from([(
            connection.id.clone(),
            scryer_domain::ExternalAccountProvider::Jellyfin,
        )]);

        assert!(is_eligible_playback_connection(
            &connection,
            &active_accounts
        ));
        connection.enabled = false;
        assert!(!is_eligible_playback_connection(
            &connection,
            &active_accounts
        ));
        connection.enabled = true;
        connection.id = "another-connection".into();
        assert!(!is_eligible_playback_connection(
            &connection,
            &active_accounts
        ));
    }

    #[test]
    fn playback_urls_never_include_connection_credentials() {
        let mut connection = connection(MediaServerProvider::Jellyfin);
        connection.api_key = Some("super-secret-token".into());

        let href = playback_href(&connection, "item-1").expect("playback URL");

        assert!(!href.contains("super-secret-token"));
    }

    fn version(id: &str, title: &str, edition: Option<&str>) -> MediaServerTitleVersion {
        MediaServerTitleVersion {
            connection_id: "plex-main".into(),
            title_id: title.into(),
            provider_item_id: id.into(),
            edition: edition.map(Into::into),
        }
    }

    #[test]
    fn a_movie_with_an_item_per_edition_links_to_each() {
        let now = chrono::Utc::now();
        let connection = MediaServerConnection {
            id: "plex-main".into(),
            provider: MediaServerProvider::Plex,
            display_name: "Plex".into(),
            base_url: "https://plex.tv".into(),
            external_url: None,
            enabled: true,
            login_enabled: true,
            linking_enabled: true,
            auto_add_enabled: false,
            default_app_permissions: Default::default(),
            default_library_grants: Vec::new(),
            machine_id: Some("machine-1".into()),
            api_key: None,
            emby_server_id: None,
            emby_connect_enabled: false,
            silo_api_url: None,
            silo_server_id: None,
            path_mappings: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        let connections = HashMap::from([(connection.id.clone(), connection)]);
        let mapping = |title: &str, item: &str| MediaServerPlaybackItem {
            connection_id: "plex-main".into(),
            entity_kind: MediaServerPlaybackEntityKind::Title,
            entity_id: title.into(),
            provider_item_id: item.into(),
            last_seen_at: now,
        };
        let links = |accounts: &HashSet<_>| {
            links_by_entity(
                vec![mapping("heat", "7"), mapping("blade-runner", "12")],
                vec![
                    version("12", "blade-runner", Some("Workprint")),
                    version("11", "blade-runner", Some("Final Cut")),
                    // The same cut in another library, and a plain copy.
                    version("9", "blade-runner", Some("final cut")),
                    version("10", "blade-runner", None),
                ],
                &connections,
                accounts,
            )
        };

        let linked = links(&HashSet::from([(
            "plex-main".to_string(),
            scryer_domain::ExternalAccountProvider::Plex,
        )]));
        let of = |title: &str| {
            linked[&(MediaServerPlaybackEntityKind::Title, title.to_string())]
                .iter()
                .map(|link| {
                    (
                        link.edition_key.as_deref(),
                        link.edition_name.as_deref(),
                        link.href.rsplit("%2F").next().unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(of("heat"), [(None, None, "7")]);
        assert_eq!(
            of("blade-runner"),
            [
                (Some(""), None, "10"),
                (Some("final_cut"), Some("final cut"), "9"),
                (Some("workprint"), Some("Workprint"), "12"),
            ]
        );
        // As for any link, a caller who linked no account gets none.
        assert!(links(&HashSet::new()).is_empty());
    }
}
