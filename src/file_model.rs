use std::{cell::RefCell, num::NonZeroUsize, path::PathBuf, rc::Rc};

use lru::LruCache;
use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet, fast::RandomState};
use slint::{
    Image, Model, ModelNotify, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

use crate::thumbnailer::{PreviewPosition, ThumbnailData, ThumbnailRequest, Thumbnailer};
use crate::{FileData, FileType, FilterMode, SortMode};

const PREVIEW_CACHE_CAPACITY: usize = 200;
const THUMBNAIL_WORKERS: usize = 2;
const THUMBNAIL_MAX_SIZE: u32 = 256;

#[derive(Debug, Clone)]
pub enum FilePreview {
    Image(Image),
    Audio(ModelRc<f32>),
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub id: i32,
    pub name: SharedString,
    pub lowercase_name: String,
    pub path: SharedString,
    pub file_type: FileType,
}

struct FileModelInner {
    files: Vec<FileEntry>,
    id_to_raw_idx: RapidHashMap<i32, u32>,
    visible_indices: Vec<u32>,

    sort: SortMode,
    filter_text: Option<String>,
    filter_mode: FilterMode,

    active_id: Option<i32>,
    active_row: Option<usize>,

    preview_cache: LruCache<i32, FilePreview, RandomState>,
    pending_thumbnails: RapidHashSet<i32>,
}

impl FileModelInner {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            id_to_raw_idx: RapidHashMap::default(),
            visible_indices: Vec::new(),
            sort: SortMode::None,
            filter_text: None,
            filter_mode: FilterMode {
                audio: true,
                video: true,
                animated_image: true,
                image: true,
            },
            active_id: None,
            active_row: None,
            preview_cache: LruCache::with_hasher(
                NonZeroUsize::new(PREVIEW_CACHE_CAPACITY).unwrap(),
                RandomState::new(),
            ),
            pending_thumbnails: RapidHashSet::new(),
        }
    }


    fn visible_row_by_id(&self, id: i32) -> Option<usize> {
        let &raw_idx = self.id_to_raw_idx.get(&id)?;
        self.visible_indices.iter().position(|&idx| idx == raw_idx)
    }

    #[allow(dead_code)]
    pub fn has_active_filters(&self) -> bool {
        self.filter_text.is_some()
            || !self.filter_mode.animated_image
            || !self.filter_mode.image
            || !self.filter_mode.audio
            || !self.filter_mode.video
    }


    fn matches_type(file_type: FileType, mode: &FilterMode) -> bool {
        match file_type {
            FileType::Image => mode.image,
            FileType::Audio => mode.audio,
            FileType::Video => mode.video,
            FileType::AnimatedImage => mode.animated_image,
            _ => false,
        }
    }


    fn matches_filter(&self, file: &FileEntry) -> bool {
        if !Self::matches_type(file.file_type, &self.filter_mode) {
            return false;
        }
        match &self.filter_text {
            Some(query) => file.lowercase_name.contains(query),
            None => true,
        }
    }


    fn remove_by_id(&mut self, id: i32) -> Option<usize> {
        let raw_idx = self.id_to_raw_idx.remove(&id)?;
        let visible_row = self.visible_indices.iter().position(|&idx| idx == raw_idx);

        self.files.remove(raw_idx as usize);
        for idx in self.id_to_raw_idx.values_mut() {
            if *idx > raw_idx {
                *idx -= 1;
            }
        }
        if self.active_id == Some(id) {
            self.active_id = None;
            self.active_row = None;
        }

        self.preview_cache.pop(&id);
        self.pending_thumbnails.remove(&id);

        self.rebuild_view();
        visible_row
    }


    fn rebuild_view(&mut self) {
        let mut indices: Vec<u32> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| self.matches_filter(file))
            .map(|(idx, _)| idx as u32)
            .collect();

        match self.sort {
            SortMode::None => {}
            SortMode::NameAsc => {
                indices.sort_by(|&a, &b| {
                    natord::compare(&self.files[a as usize].name, &self.files[b as usize].name)
                });
            }
            SortMode::NameDesc => {
                indices.sort_by(|&a, &b| {
                    natord::compare(&self.files[a as usize].name, &self.files[b as usize].name)
                        .reverse()
                });
            }
        }

        self.visible_indices = indices;
        self.sync_active_row();
    }


    fn sync_active_row(&mut self) {
        self.active_row = self.active_id.and_then(|id| self.visible_row_by_id(id));
    }


    fn compare_entries(&self, a_idx: u32, b: &FileEntry) -> std::cmp::Ordering {
        let ord = natord::compare(&self.files[a_idx as usize].name, &b.name);
        match self.sort {
            SortMode::NameDesc => ord.reverse(),
            _ => ord,
        }
    }
}

pub struct FileModel {
    inner: RefCell<FileModelInner>,
    thumbnailer: Thumbnailer,
    notify: ModelNotify,
}

impl FileModel {
    pub fn new() -> Self {
        Self {
            inner: RefCell::new(FileModelInner::new()),
            thumbnailer: Thumbnailer::new(THUMBNAIL_WORKERS),
            notify: ModelNotify::default(),
        }
    }

    pub fn remove_by_id(&self, id: i32) -> Option<usize> {
        let row = self.inner.borrow_mut().remove_by_id(id)?;
        // self.notify.row_removed(row, 1);
        self.notify.reset();
        Some(row)
    }

    pub fn visible_row_by_id(&self, id: i32) -> Option<usize> {
        self.inner.borrow().visible_row_by_id(id)
    }


    pub fn file_info(&self, id: i32) -> Option<(SharedString, SharedString)> {
        let inner = self.inner.borrow();
        let &raw_idx = inner.id_to_raw_idx.get(&id)?;
        let file = inner.files.get(raw_idx as usize)?;
        Some((file.name.clone(), file.path.clone()))
    }


    pub fn set_active_id(&self, id: i32) -> Option<usize> {
        let mut inner = self.inner.borrow_mut();
        inner.active_id = Some(id);
        inner.sync_active_row();
        inner.active_row
    }


    pub fn active_row(&self) -> Option<usize> {
        self.inner.borrow().active_row
    }


    pub fn shift_active(&self, delta: i32) -> Option<i32> {
        let mut inner = self.inner.borrow_mut();
        let len = inner.visible_indices.len();
        if len == 0 {
            return None;
        }

        let max = (len - 1) as isize;
        let base = inner.active_row.unwrap_or(0) as isize;
        let d = delta as isize;

        let next_row: isize = if d > 0 {
            if base == max {0} else {(base + d).min(max)}
        } else if d < 0 {
            if base == 0 {max} else {(base + d).max(0)}
        } else {
            base
        };

        let next_row = next_row as usize;
        let raw_idx = inner.visible_indices[next_row] as usize;
        let next_id = inner.files.get(raw_idx)?.id;

        inner.active_row = Some(next_row);
        inner.active_id = Some(next_id);
        Some(next_id)
    }


    pub fn push(&self, entry: FileEntry) {
        let mut inner = self.inner.borrow_mut();
        let raw_idx = inner.files.len() as u32;
        let matches = inner.matches_filter(&entry);
        let sort = inner.sort;

        inner.id_to_raw_idx.insert(entry.id, raw_idx);

        if !matches {
            inner.files.push(entry);
            return;
        }

        let insert_pos = match sort {
            SortMode::None => inner.visible_indices.len(),
            SortMode::NameAsc | SortMode::NameDesc => inner
                .visible_indices
                .binary_search_by(|&existing_idx| inner.compare_entries(existing_idx, &entry))
                .unwrap_or_else(|pos| pos),
        };

        inner.files.push(entry);
        inner.visible_indices.insert(insert_pos, raw_idx);

        if let Some(active) = inner.active_row
            && insert_pos <= active {
                inner.active_row = Some(active + 1);
            }

        drop(inner);

        self.notify.row_added(insert_pos, 1);
    }


    pub fn set_filter_mode(&self, mode: FilterMode) {
        let mut inner = self.inner.borrow_mut();
        inner.filter_mode = mode;
        inner.rebuild_view();
        drop(inner);
        self.notify.reset();
    }


    pub fn set_search_query(&self, query: &str) {
        let mut inner = self.inner.borrow_mut();
        inner.filter_text = (!query.is_empty()).then(|| query.to_lowercase());
        inner.rebuild_view();
        drop(inner);
        self.notify.reset();
    }


    pub fn set_sort(&self, sort: SortMode) {
        let mut inner = self.inner.borrow_mut();
        inner.sort = sort;
        inner.rebuild_view();
        drop(inner);
        self.notify.reset();
    }


    pub fn poll_thumbnails(&self) {
        while let Ok(res) = self.thumbnailer.res_rx.try_recv() {
            let preview = match res.data {
                ThumbnailData::Image {
                    width,
                    height,
                    rgba,
                } => {
                    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                    buf.make_mut_bytes().copy_from_slice(&rgba);
                    FilePreview::Image(Image::from_rgba8(buf))
                }
                ThumbnailData::Svg { path } => {
                    let Ok(img) = Image::load_from_path(&path) else {
                        self.inner.borrow_mut().pending_thumbnails.remove(&res.id);
                        continue;
                    };
                    FilePreview::Image(img)
                }
                ThumbnailData::Audio { bars } => {
                    FilePreview::Audio(Rc::new(VecModel::from(bars)).into())
                }
            };

            let visible_row = {
                let mut inner = self.inner.borrow_mut();
                inner.pending_thumbnails.remove(&res.id);
                if inner.id_to_raw_idx.contains_key(&res.id) {
                    inner.preview_cache.put(res.id, preview);
                    inner.visible_row_by_id(res.id)
                } else {
                    None
                }
            };

            if let Some(row) = visible_row {
                self.notify.row_changed(row);
            }
        }
    }

    pub fn clear(&self) {
        let old_count = {
            let mut inner = self.inner.borrow_mut();
            let count = inner.visible_indices.len();
            inner.files.clear();
            inner.id_to_raw_idx.clear();
            inner.visible_indices.clear();
            inner.preview_cache.clear();
            inner.pending_thumbnails.clear();
            inner.active_id = None;
            inner.active_row = None;
            count
        };
        if old_count > 0 {
            self.notify.row_removed(0, old_count);
        }
    }
}


impl Default for FileModel {
    fn default() -> Self {
        Self::new()
    }
}


impl Model for FileModel {
    type Data = FileData;


    fn row_count(&self) -> usize {
        self.inner.borrow().visible_indices.len()
    }


    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let mut inner = self.inner.borrow_mut();
        let &raw_idx = inner.visible_indices.get(row)?;
        let file = inner.files.get(raw_idx as usize)?.clone();

        let preview = if let Some(cached) = inner.preview_cache.get(&file.id).cloned() {
            cached
        } else {
            if !inner.pending_thumbnails.contains(&file.id) {
                let req = ThumbnailRequest {
                    id: file.id,
                    path: PathBuf::from(file.path.as_str()),
                    position: PreviewPosition::Auto,
                    max_size: THUMBNAIL_MAX_SIZE,
                };
                if let Some(evicted) = self.thumbnailer.request(req) {
                    inner.pending_thumbnails.remove(&evicted.id);
                }
                inner.pending_thumbnails.insert(file.id);
            }
            FilePreview::Image(Image::default())
        };

        let (icon, audio_bars, has_audio_preview) = match preview {
            FilePreview::Audio(bars) => (Image::default(), bars, true),
            FilePreview::Image(img) => (img, ModelRc::default(), false),
        };

        Some(FileData {
            icon,
            id: file.id,
            name: file.name,
            path: file.path,
            r#type: file.file_type,
            audio_bars,
            has_audio_preview,
        })
    }
    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}
