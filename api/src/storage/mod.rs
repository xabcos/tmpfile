mod file_server;
mod memory_store;
mod redis_store;
mod token;

use crate::config::MAX_FILE_EXTENSION_LENGTH;
use crate::error::AppError;
use crate::models::FileMetadata;
use memory_store::MemoryStore;
use redis_store::RedisStore;

pub use file_server::FileServer;
pub use token::TokenGenerator;

pub type StoredFile = (String, FileMetadata);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSort {
    UploadedAt,
    Size,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadClaim {
    Allowed { new_count: i32 },
    LimitReached,
}

pub(crate) enum MetadataStore {
    Memory(MemoryStore),
    Redis(RedisStore),
}

impl MetadataStore {
    pub(crate) async fn save(&self, token: &str, metadata: FileMetadata) -> AppResult<()> {
        match self {
            Self::Memory(store) => store.save(token, metadata).await,
            Self::Redis(store) => store.save(token, metadata).await,
        }
    }

    pub(crate) async fn load(&self, token: &str) -> AppResult<FileMetadata> {
        match self {
            Self::Memory(store) => store.load(token).await,
            Self::Redis(store) => store.load(token).await,
        }
    }

    pub(crate) async fn claim_download(&self, token: &str) -> AppResult<DownloadClaim> {
        match self {
            Self::Memory(store) => store.claim_download(token).await,
            Self::Redis(store) => store.claim_download(token).await,
        }
    }

    pub(crate) async fn remove(&self, token: &str) -> AppResult<()> {
        match self {
            Self::Memory(store) => store.remove(token).await,
            Self::Redis(store) => store.remove(token).await,
        }
    }

    pub(crate) async fn list_expired(&self, limit: usize) -> AppResult<Vec<StoredFile>> {
        match self {
            Self::Memory(store) => store.list_expired(limit).await,
            Self::Redis(store) => store.list_expired(limit).await,
        }
    }

    pub(crate) async fn list_files(
        &self,
        offset: usize,
        limit: usize,
        sort_by: FileSort,
        desc: bool,
    ) -> AppResult<(Vec<StoredFile>, usize)> {
        match self {
            Self::Memory(store) => store.list_files(offset, limit, sort_by, desc).await,
            Self::Redis(store) => store.list_files(offset, limit, sort_by, desc).await,
        }
    }
}

type AppResult<T> = Result<T, AppError>;

fn is_valid_extension(extension: &str) -> bool {
    extension.is_empty()
        || (extension.len() <= MAX_FILE_EXTENSION_LENGTH
            && extension
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()))
}

fn sort_and_paginate_files(
    mut files: Vec<StoredFile>,
    offset: usize,
    limit: usize,
    sort_by: FileSort,
    desc: bool,
) -> (Vec<StoredFile>, usize) {
    let total = files.len();
    if limit == 0 || offset >= total {
        return (Vec::new(), total);
    }

    let mut compare = |left: &StoredFile, right: &StoredFile| {
        let primary = match sort_by {
            FileSort::UploadedAt => left.1.uploaded_at.cmp(&right.1.uploaded_at),
            FileSort::Size => left.1.size.cmp(&right.1.size),
            FileSort::Name => left.1.original_name.cmp(&right.1.original_name),
        };
        let primary = if desc { primary.reverse() } else { primary };

        primary.then_with(|| left.0.cmp(&right.0))
    };

    let end = offset.saturating_add(limit).min(total);
    // Partition at both page boundaries. Deep pages need only their own
    // entries sorted, even when the requested range reaches the last file.
    if end < total {
        files.select_nth_unstable_by(end, &mut compare);
    }
    if offset > 0 {
        files[..end].select_nth_unstable_by(offset, &mut compare);
    }
    files[offset..end].sort_unstable_by(compare);

    let page = files.into_iter().skip(offset).take(end - offset).collect();
    (page, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use std::time::Duration;

    fn stored_file(token: &str, name: &str, size: i64, second: i64) -> StoredFile {
        let uploaded_at = Timestamp::from_second(second).unwrap();
        (
            token.to_string(),
            FileMetadata {
                original_name: name.to_string(),
                size,
                extension: String::new(),
                is_video_ticket: false,
                uploaded_at,
                expires_at: uploaded_at + Duration::from_hours(1),
                download_count: 0,
                download_limit: 0,
            },
        )
    }

    #[test]
    fn deep_pages_match_the_sorted_slice_with_ties() {
        let files = (0..57)
            .rev()
            .map(|n| stored_file(&format!("{n:02}"), "file", n % 4, n))
            .collect::<Vec<_>>();
        let mut expected = files.clone();
        expected.sort_by_key(|(token, meta)| (std::cmp::Reverse(meta.size), token.clone()));
        for offset in [0, 1, 24, 50, 56, 57] {
            let (page, total) =
                sort_and_paginate_files(files.clone(), offset, 10, FileSort::Size, true);
            assert_eq!(total, expected.len());
            assert!(
                page.iter().map(|item| &item.0).eq(expected
                    .iter()
                    .skip(offset)
                    .take(10)
                    .map(|item| &item.0))
            );
        }
    }

    #[test]
    fn sorting_is_deterministic_and_pagination_cannot_overflow() {
        let files = vec![
            stored_file("b", "same", 10, 1),
            stored_file("a", "same", 10, 1),
            stored_file("c", "other", 20, 2),
        ];

        let (page, total) = sort_and_paginate_files(files.clone(), 0, 2, FileSort::Name, false);
        assert_eq!(total, 3);
        assert_eq!(
            page.into_iter().map(|(token, _)| token).collect::<Vec<_>>(),
            ["c", "a"]
        );

        let (page, total) = sort_and_paginate_files(files.clone(), 1, 1, FileSort::Name, false);
        assert_eq!(total, 3);
        assert_eq!(
            page.into_iter().map(|(token, _)| token).collect::<Vec<_>>(),
            ["a"]
        );

        let (page, total) = sort_and_paginate_files(files.clone(), 0, 0, FileSort::Name, false);
        assert_eq!(total, 3);
        assert!(page.is_empty());

        let (page, total) =
            sort_and_paginate_files(files, usize::MAX, usize::MAX, FileSort::Size, true);
        assert_eq!(total, 3);
        assert!(page.is_empty());
    }
}
