use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::Arc,
};

use image::{RgbaImage, imageops::FilterType};
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};

use crate::client::Client;

const CAPACITY: usize = 256;
const CONCURRENCY: usize = 6;

pub(crate) enum CoverArt {
    Image(Arc<RgbaImage>),
    Missing,
}

impl CoverArt {
    fn image(&self) -> Option<&RgbaImage> {
        match *self {
            Self::Image(ref art) => Some(art.as_ref()),
            Self::Missing => None,
        }
    }
}

struct Request {
    book: String,
    handle: AbortHandle,
    visible: bool,
}

#[derive(Default)]
pub(crate) struct Covers {
    cache: HashMap<String, CoverArt>,
    order: VecDeque<String>,
    loading: BTreeMap<Id, Request>,
    jobs: JoinSet<Option<CoverArt>>,
}

impl Covers {
    pub(crate) fn image(&self, id: &str) -> Option<&RgbaImage> {
        self.cache.get(id).and_then(CoverArt::image)
    }

    pub(crate) fn prioritize(&mut self, client: &Client, ids: &[(&str, bool)]) {
        let wanted: HashSet<_> = ids.iter().map(|&(id, _)| id).collect();
        let visible: HashSet<_> = ids
            .iter()
            .filter_map(|&(id, shown)| shown.then_some(id))
            .collect();
        for request in self.loading.values_mut() {
            request.visible = visible.contains(request.book.as_str());
            if !wanted.contains(request.book.as_str()) {
                request.handle.abort();
            }
        }
        for &(id, _) in ids {
            if self.cache.contains_key(id) {
                self.touch(id);
            } else if self.jobs.len() < CONCURRENCY
                && !self.loading.values().any(|request| request.book == id)
            {
                let api = client.clone();
                let book = id.to_owned();
                let handle = self.jobs.spawn(async move { fetch(&api, &book).await });
                self.loading.insert(
                    handle.id(),
                    Request {
                        book: id.to_owned(),
                        handle,
                        visible: visible.contains(id),
                    },
                );
            }
        }
    }

    fn touch(&mut self, id: &str) {
        self.order.retain(|entry| entry != id);
        self.order.push_back(id.to_owned());
    }

    pub(crate) async fn ready(&mut self) -> bool {
        let Some(result) = self.jobs.join_next_with_id().await else {
            return std::future::pending().await;
        };
        self.finish(result)
    }

    pub(crate) fn drain(&mut self) -> bool {
        let mut changed = false;
        while let Some(result) = self.jobs.try_join_next_with_id() {
            changed |= self.finish(result);
        }
        changed
    }

    fn finish(&mut self, result: Result<(Id, Option<CoverArt>), JoinError>) -> bool {
        let (job, decoded) = match result {
            Ok(done) => done,
            Err(error) => (error.id(), None),
        };
        let Some(Request {
            book: id, visible, ..
        }) = self.loading.remove(&job)
        else {
            return false;
        };
        let Some(art) = decoded else {
            return false;
        };
        let visible_change = visible && matches!(art, CoverArt::Image(_));
        self.touch(&id);
        self.cache.insert(id, art);
        if self.order.len() > CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        visible_change
    }
}

async fn fetch(api: &Client, book: &str) -> Option<CoverArt> {
    match api.cover(book).await {
        Ok(Some(bytes)) => tokio::task::spawn_blocking(move || decode(&bytes))
            .await
            .ok(),
        Ok(None) | Err(_) => Some(CoverArt::Missing),
    }
}

fn decode(bytes: &[u8]) -> CoverArt {
    image::load_from_memory(bytes).map_or(CoverArt::Missing, |art| {
        CoverArt::Image(Arc::new(
            art.resize_to_fill(168, 252, FilterType::Lanczos3)
                .into_rgba8(),
        ))
    })
}
