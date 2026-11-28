use slint::{Image, Model, ModelNotify, Rgba8Pixel, SharedPixelBuffer, SharedString};
use lru::LruCache;
use crate::{FileData, FileType, thumbnailer::{PreviewPosition, ThumbnailRequest, Thumbnailer}};
use rapidhash::{HashSetExt, RapidHashSet, fast::RandomState};
use std::{cell::RefCell, num::NonZeroUsize, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    None,
    NameAsc,
    NameDesc,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: SharedString,
    pub lowercase_name: String,
    pub path: SharedString,
    pub file_type: FileType,
}

pub struct FileModel {
    files: RefCell<Vec<FileEntry>>,
    indices: RefCell<Vec<i32>>,
    sort: RefCell<SortMode>,
    filter: RefCell<Option<String>>,

    thumbnailer: Thumbnailer,
    img_cache: RefCell<LruCache<String, Image, RandomState>>,
    requested: RefCell<RapidHashSet<String>>,

    notify: ModelNotify,
}

impl FileModel {
    pub fn new() -> Self {
        Self {
            files: RefCell::new(vec![]),
            indices: RefCell::new(vec![]),
            sort: RefCell::new(SortMode::None),
            filter: RefCell::new(None),
            img_cache: RefCell::new(LruCache::with_hasher(
                NonZeroUsize::new(200).unwrap(), RandomState::new())),
            requested: RefCell::new(RapidHashSet::new()),
            thumbnailer: Thumbnailer::new(1),
            notify: ModelNotify::default(),
        }
    }

    pub fn push(&self, val: FileEntry) {
        let sort = *self.sort.borrow();
        let filter = self.filter.borrow();

        let mut files = self.files.borrow_mut();
        let idx = files.len();
        files.push(val);
        drop(files);

        if sort == SortMode::None && filter.is_none() {
            let mut indices = self.indices.borrow_mut();
            let changed_row = indices.len();
            indices.push(idx as i32);
            self.notify.row_added(changed_row, 1);
        } else {
            self.recalculate_indices();
        }
    }

    pub fn recalculate_indices(&self) {
        let files = self.files.borrow();
        let filter = self.filter.borrow();
        let sort = *self.sort.borrow();
        let mut indices: Vec<i32> = files.iter().enumerate()
            .filter(|(_, file)| {
                if let Some(filter) = filter.as_ref() {
                    file.lowercase_name.contains(filter)
                } else {
                    true
                }
            })
            .map(|(idx, _)| idx as i32)
            .collect();

        if sort == SortMode::NameAsc {
            indices.sort_by(|&a, &b| {
                natord::compare(
                    &files[a as usize].name,
                    &files[b as usize].name
                )
            });
        } else if sort == SortMode::NameDesc {
            indices.sort_by(|&a, &b| {
                natord::compare(
                    &files[a as usize].name,
                    &files[b as usize].name
                ).reverse()
            });
        }

        *self.indices.borrow_mut() = indices;
        self.notify.reset();
    }

    pub fn update_icons(&self) {
        while let Ok(res) = self.thumbnailer.res_rx.try_recv() {
            let files = self.files.borrow();
            let Some(file) = files.get(res.id as usize)
                else {continue};

            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(res.width, res.height);
            buf.make_mut_bytes().copy_from_slice(&res.rgba);
            let mut images = self.img_cache.borrow_mut();
            images.put(file.path.as_str().to_string(), Image::from_rgba8(buf));
            self.notify.reset();
        }
    }

    pub fn clear(&self) {
        let old_count = self.indices.borrow().len();
        self.files.borrow_mut().clear();
        self.indices.borrow_mut().clear();
        self.img_cache.borrow_mut().clear();
        self.requested.borrow_mut().clear();
        if old_count > 0 {
            self.notify.row_removed(0, old_count);
        }
    }
}

impl Model for FileModel {
    type Data = FileData;

    fn row_count(&self) -> usize {
        self.indices.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let indices = self.indices.borrow();
        let idx = indices.get(row)?;
        let files = self.files.borrow();
        let file = files.get(*idx as usize)?;

        let icon = if let Some(icon) = self.img_cache.borrow_mut()
            .get(file.path.as_str())
            .cloned()
        {
            icon
        } else {
            let path = file.path.as_str().to_string();
            let mut requested = self.requested.borrow_mut();
            if !requested.contains(&path) {
                if self.thumbnailer.req_tx.try_send(ThumbnailRequest {
                    id: *idx as u64,
                    path: PathBuf::from(path.clone()),
                    position: PreviewPosition::Auto,
                    max_size: 256,
                }).is_ok() {
                    requested.insert(path);
                }
            }
            Image::default()
        };

        Some(FileData {
            icon,
            idx: *idx,
            name: file.name.clone(),
            path: file.path.clone(),
            r#type: file.file_type, 
        })
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}