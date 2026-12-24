//! The files a domain event renamed or deleted, one change per file.
//!
//! The event store derives these when it appends an event and stores them in
//! `domain_event_file_changes`, in the same transaction as the event, because
//! an event's payload is stored compressed and no query can read paths out of
//! it. The Sonarr/Radarr compatibility history serves them as
//! `episodeFileRenamed`/`movieFileRenamed` and
//! `episodeFileDeleted`/`movieFileDeleted` records.

use scryer_domain::{
    DomainEventPayload, MediaFileDeletedReason, MediaPathUpdate, MediaUpdateType,
    TitleContextSnapshot,
};

/// What happened to one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileChangeKind {
    /// Renamed or moved: a new path, and the old one when known.
    Renamed,
    /// Deleted from its library folder.
    Deleted,
}

impl FileChangeKind {
    pub const ALL: [Self; 2] = [Self::Renamed, Self::Deleted];

    /// The stored code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Renamed => "renamed",
            Self::Deleted => "deleted",
        }
    }

    /// The kind a stored code names; `None` for a code this build does not
    /// know.
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == code)
    }
}

/// Why a file was deleted, in the terms of Sonarr's and Radarr's
/// `DeleteMediaFileReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileDeleteReason {
    /// Someone deleted it.
    Manual,
    /// A better release replaced it.
    Upgrade,
    /// It was no longer on disk.
    MissingFromDisk,
}

impl FileDeleteReason {
    pub const ALL: [Self; 3] = [Self::Manual, Self::Upgrade, Self::MissingFromDisk];

    /// The stored code, which is also the Arr wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Upgrade => "Upgrade",
            Self::MissingFromDisk => "MissingFromDisk",
        }
    }

    /// The reason a stored code names; `None` for a code this build does not
    /// know.
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == code)
    }

    /// The history reason of a deletion, or `None` for a purge of the recycle
    /// bin: that removes a copy the library had already lost, so it is not a
    /// file leaving its library folder.
    pub fn of(reason: MediaFileDeletedReason) -> Option<Self> {
        match reason {
            MediaFileDeletedReason::Deleted => Some(Self::Manual),
            MediaFileDeletedReason::UpgradeCleanup => Some(Self::Upgrade),
            MediaFileDeletedReason::MissingOnDisk => Some(Self::MissingFromDisk),
            MediaFileDeletedReason::RecycleBinPurged
            | MediaFileDeletedReason::RecycleBinPurgedAfterUpgrade => None,
        }
    }
}

/// One file one event renamed or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub kind: FileChangeKind,
    /// The file's path after the change: its new path for a rename, the path
    /// it was deleted from for a deletion.
    pub path: Option<String>,
    /// A renamed file's path before the change.
    pub source_path: Option<String>,
    /// The media file row, when the event names it.
    pub file_id: Option<String>,
    pub delete_reason: Option<FileDeleteReason>,
    /// The title as the history shows it, `Name (Year)`.
    pub source_title: String,
    /// The episodes the event names. The same for every change of one event.
    pub episode_ids: Vec<String>,
}

/// The file changes of one event, in the order its payload lists them. Events
/// of other types, and changes with no path at all, yield none.
pub fn file_changes(payload: &DomainEventPayload) -> Vec<FileChange> {
    match payload {
        DomainEventPayload::MediaFileRenamed(data) => renames(
            &data.title,
            &data.media_updates,
            None,
            None,
            &data.episode_ids,
        ),
        DomainEventPayload::TitleMoved(data) => renames(
            &data.title,
            &data.media_updates,
            data.destination_path.as_deref(),
            data.source_path.as_deref(),
            &[],
        ),
        DomainEventPayload::MediaFileDeleted(data) => {
            let Some(reason) = FileDeleteReason::of(data.reason) else {
                return Vec::new();
            };
            data.media_updates
                .iter()
                .filter_map(|update| non_empty(&update.path))
                .map(|path| FileChange {
                    kind: FileChangeKind::Deleted,
                    path: Some(path),
                    source_path: None,
                    file_id: data.file_id.clone(),
                    delete_reason: Some(reason),
                    source_title: source_title(&data.title),
                    episode_ids: data.episode_ids.clone(),
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Rename changes from a rename's or move's paths: the old paths (deleted)
/// paired in order with the new ones (created or modified). An unpaired path
/// still makes a change with the side it has. A move that lists no files
/// makes one change for the title folder, when it names one.
fn renames(
    title: &TitleContextSnapshot,
    updates: &[MediaPathUpdate],
    folder_path: Option<&str>,
    folder_source_path: Option<&str>,
    episode_ids: &[String],
) -> Vec<FileChange> {
    let change = |path: Option<String>, source_path: Option<String>| FileChange {
        kind: FileChangeKind::Renamed,
        path,
        source_path,
        file_id: None,
        delete_reason: None,
        source_title: source_title(title),
        episode_ids: episode_ids.to_vec(),
    };
    let mut old = updates
        .iter()
        .filter(|update| update.update_type == MediaUpdateType::Deleted)
        .filter_map(|update| non_empty(&update.path));
    let mut new = updates
        .iter()
        .filter(|update| update.update_type != MediaUpdateType::Deleted)
        .filter_map(|update| non_empty(&update.path));
    let mut changes = Vec::new();
    loop {
        match (new.next(), old.next()) {
            (None, None) => break,
            (path, source_path) => changes.push(change(path, source_path)),
        }
    }
    if changes.is_empty() {
        let path = folder_path.and_then(non_empty);
        let source_path = folder_source_path.and_then(non_empty);
        if path.is_some() || source_path.is_some() {
            changes.push(change(path, source_path));
        }
    }
    changes
}

fn non_empty(path: &str) -> Option<String> {
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_owned())
}

fn source_title(title: &TitleContextSnapshot) -> String {
    match title.year {
        Some(year) => format!("{} ({year})", title.title_name),
        None => title.title_name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scryer_domain::{
        DomainExternalIds, MediaFacet, MediaFileDeletedEventData, MediaFileRenamedEventData,
        ProfileSlot,
    };

    fn title() -> TitleContextSnapshot {
        TitleContextSnapshot {
            title_name: "Harbor Lights".into(),
            facet: MediaFacet::Movie,
            external_ids: DomainExternalIds::default(),
            poster_url: None,
            year: Some(2021),
        }
    }

    fn update(path: &str, update_type: MediaUpdateType) -> MediaPathUpdate {
        MediaPathUpdate {
            path: path.into(),
            update_type,
        }
    }

    #[test]
    fn codes_round_trip_and_unknown_codes_read_as_none() {
        for kind in FileChangeKind::ALL {
            assert_eq!(FileChangeKind::parse(kind.as_str()), Some(kind));
        }
        for reason in FileDeleteReason::ALL {
            assert_eq!(FileDeleteReason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(FileChangeKind::parse("imported"), None);
        assert_eq!(FileDeleteReason::parse("manual"), None);
    }

    #[test]
    fn a_rename_pairs_each_old_path_with_its_new_one() {
        let changes = file_changes(&DomainEventPayload::MediaFileRenamed(
            MediaFileRenamedEventData {
                title: title(),
                media_updates: vec![
                    update("/m/a-old.mkv", MediaUpdateType::Deleted),
                    update("/m/a-new.mkv", MediaUpdateType::Created),
                    update("/m/b-old.mkv", MediaUpdateType::Deleted),
                    update("/m/b-new.mkv", MediaUpdateType::Created),
                    update("  ", MediaUpdateType::Created),
                ],
                renamed_count: 2,
                episode_ids: vec!["ep-1".into()],
            },
        ));
        let pairs: Vec<_> = changes
            .iter()
            .map(|change| (change.path.as_deref(), change.source_path.as_deref()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (Some("/m/a-new.mkv"), Some("/m/a-old.mkv")),
                (Some("/m/b-new.mkv"), Some("/m/b-old.mkv")),
            ]
        );
        assert!(changes.iter().all(|change| {
            change.kind == FileChangeKind::Renamed
                && change.source_title == "Harbor Lights (2021)"
                && change.episode_ids == ["ep-1"]
        }));
    }

    #[test]
    fn a_deletion_keeps_its_reason_and_a_purge_is_not_history() {
        let deleted = |reason| {
            file_changes(&DomainEventPayload::MediaFileDeleted(
                MediaFileDeletedEventData {
                    title: title(),
                    media_updates: vec![update("/m/a.mkv", MediaUpdateType::Deleted)],
                    file_id: Some("file-1".into()),
                    reason,
                    episode_ids: Vec::new(),
                    profile_slot: ProfileSlot::main(),
                },
            ))
        };
        let changes = deleted(MediaFileDeletedReason::UpgradeCleanup);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, FileChangeKind::Deleted);
        assert_eq!(changes[0].path.as_deref(), Some("/m/a.mkv"));
        assert_eq!(changes[0].file_id.as_deref(), Some("file-1"));
        assert_eq!(changes[0].delete_reason, Some(FileDeleteReason::Upgrade));
        assert_eq!(
            deleted(MediaFileDeletedReason::Deleted)[0].delete_reason,
            Some(FileDeleteReason::Manual)
        );
        assert_eq!(
            deleted(MediaFileDeletedReason::MissingOnDisk)[0].delete_reason,
            Some(FileDeleteReason::MissingFromDisk)
        );
        assert!(deleted(MediaFileDeletedReason::RecycleBinPurged).is_empty());
        assert!(deleted(MediaFileDeletedReason::RecycleBinPurgedAfterUpgrade).is_empty());
    }
}
