use slint::{Image, Model, ModelNotify, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use lru::LruCache;
use crate::{FileData, FileType, FilterMode, SortMode, thumbnailer::{PreviewPosition, ThumbnailData, ThumbnailRequest, Thumbnailer}};
use rapidhash::{HashSetExt, RapidHashSet, fast::RandomState};
use std::{cell::RefCell, num::NonZeroUsize, path::PathBuf, rc::Rc};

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

pub struct FileModel {
    files: RefCell<Vec<FileEntry>>,
    indices: RefCell<Vec<i32>>,
    sort: RefCell<SortMode>,
    filter: RefCell<Option<String>>,
    filter_mode: RefCell<FilterMode>,

    thumbnailer: Thumbnailer,
    img_cache: RefCell<LruCache<String, FilePreview, RandomState>>,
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
            filter_mode: RefCell::new(FilterMode {
                audio: true,
                video: true,
                animated_image: true,
                image: true,
            }),
            img_cache: RefCell::new(LruCache::with_hasher(
                NonZeroUsize::new(200).unwrap(), RandomState::new())),
            requested: RefCell::new(RapidHashSet::new()),
            thumbnailer: Thumbnailer::new(1),
            notify: ModelNotify::default(),
        }
    }

    pub fn get_name_path(
        &self, idx: usize
    ) -> Option<(SharedString, SharedString)> {
        let files = self.files.borrow();
        let file = files.get(idx)?;
        Some((file.name.clone(), file.path.clone()))
    }

    pub fn push(&self, val: FileEntry) {
        let sort = *self.sort.borrow();

        let mut files = self.files.borrow_mut();
        let idx = files.len();
        files.push(val);
        drop(files);

        if sort == SortMode::None && !self.is_filter() {
            let mut indices = self.indices.borrow_mut();
            let changed_row = indices.len();
            indices.push(idx as i32);
            self.notify.row_added(changed_row, 1);
        } else {
            self.recalculate_indices();
        }
    }

    pub fn set_filter_mode(&self, f: FilterMode) {
        *self.filter_mode.borrow_mut() = f;
        self.recalculate_indices();
    }

    pub fn set_filter(&self, s: &str) {
        if s == "" {
            *self.filter.borrow_mut() = None;
        } else {
            *self.filter.borrow_mut() = Some(s.to_string());
        }
        self.recalculate_indices();
    }

    pub fn set_sort(&self, s: SortMode) {
        *self.sort.borrow_mut() = s;
        self.recalculate_indices();
    }

    pub fn is_type(t: FileType, f: &FilterMode) -> bool {
        t == FileType::Image && f.image ||
        t == FileType::Audio && f.audio ||
        t == FileType::Video && f.video
    }

    pub fn is_filter(&self) -> bool {
        let m = self.filter_mode.borrow();
        self.filter.borrow().is_some() || 
            !m.animated_image || !m.image || !m.audio || !m.video
    }

    pub fn recalculate_indices(&self) {
        let files = self.files.borrow();
        let filter = self.filter.borrow();
        let mode = self.filter_mode.borrow();
        let sort = *self.sort.borrow();
        let mut indices: Vec<i32> = files.iter().enumerate()
            .filter(|(_, file)| {
                let is_type = Self::is_type(file.file_type, &mode);
                is_type && if let Some(filter) = filter.as_ref() {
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
            if let ThumbnailData::Image { width, height, rgba } = res.data {
                let files = self.files.borrow();
                let Some(file) = files.get(res.id as usize)
                    else {continue};
    
                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                buf.make_mut_bytes().copy_from_slice(&rgba);
                let mut images = self.img_cache.borrow_mut();
                images.put(
                    file.path.as_str().to_string(),
                    FilePreview::Image(Image::from_rgba8(buf))
                );
                self.notify.reset();
            } else if let ThumbnailData::Svg { path } = res.data {
                let files = self.files.borrow();
                let Some(file) = files.get(res.id as usize)
                    else {continue};
                let Ok(img) = Image::load_from_path(&path)
                    else {continue};
                let mut images = self.img_cache.borrow_mut();
                images.put(
                    file.path.as_str().to_string(),
                    FilePreview::Image(img)
                );
                self.notify.reset();
            } else if let ThumbnailData::Audio { bars } = res.data {
                let files = self.files.borrow();
                let Some(file) = files.get(res.id as usize)
                    else {continue};
                let mut images = self.img_cache.borrow_mut();
                images.put(
                    file.path.as_str().to_string(),
                    FilePreview::Audio(Rc::new(VecModel::from(bars)).into())
                );
                self.notify.reset();
            }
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

        let preview = if let Some(p) = self.img_cache.borrow_mut()
            .get(file.path.as_str())
            .cloned()
        {
            p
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
            FilePreview::Image(Image::default())
        };

        let (icon, bars, has_audio_preview) = match preview {
            FilePreview::Audio(bars) => (Image::default(), bars, true),
            FilePreview::Image(img) => (img, ModelRc::<f32>::default(), false),
        };

        Some(FileData {
            icon,
            id: file.id,
            name: file.name.clone(),
            path: file.path.clone(),
            r#type: file.file_type, 
            audio_bars: bars,
            has_audio_preview,
        })
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}