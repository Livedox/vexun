use crate::file_model::FileEntry;
use crate::{FileData, FileType};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

pub static ID: AtomicI32 = AtomicI32::new(0);

pub static FILE_SEARCH_CURRENTLY: Mutex<Option<String>> = 
    Mutex::new(None);

pub fn spawn_file_worker(
    dirs: Vec<PathBuf>,
) -> (std::thread::JoinHandle<()>, flume::Receiver<FileEntry>) {
    let (tx, rx) = flume::unbounded();
    let mut searched_count = 0;
    (std::thread::spawn(move || {
        let skip_other_file = true;

        'outer: for dir in dirs {
            let iter = walkdir::WalkDir::new(&dir)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|d| d.file_type().is_file());

            for file in iter {
                if tx.is_disconnected() {
                    break 'outer;
                }
                searched_count += 1;
                let Some(file_name) = file.file_name().to_str() else { continue };
                let Some(file_path) = file.path().to_str() else { continue };

                if searched_count > 10 {
                    *FILE_SEARCH_CURRENTLY.lock().unwrap() = 
                        Some(file_path.to_string());
                    searched_count = 0
                }

                let file_type = if file_name.ends_with(".svg") {
                    FileType::Image
                } else {
                    let Ok(Some(kind)) = infer::get_from_path(file.path()) else {
                        continue;
                    };
                    match kind.matcher_type() {
                        infer::MatcherType::Audio => FileType::Audio,
                        infer::MatcherType::Video => FileType::Video,
                        infer::MatcherType::Image => {
                            if is_animated_image(file.path(), kind.extension()) {
                                FileType::AnimatedImage
                            } else {
                                FileType::Image
                            }
                        },
                        _ => FileType::Other,
                    }
                };

                if skip_other_file && file_type == FileType::Other {
                    continue;
                }

                let name = String::from(file_name);
                let lowercase_name = name.to_lowercase();
                let path = String::from(file_path);
                let data = FileEntry {
                    id: ID.fetch_add(1, Ordering::Relaxed),
                    name: name.into(),
                    path: path.into(),
                    file_type,
                    lowercase_name,
                };

                if tx.send(data).is_err() {
                    break 'outer;
                }
            }
        }
        *FILE_SEARCH_CURRENTLY.lock().unwrap() = None;
    }), rx)
}


fn is_animated_image(path: &std::path::Path, ext: &str) -> bool {
    match ext {
        "gif" => true,
        "webp" | "png" | "avif" => {
            let Ok(mut f) = std::fs::File::open(path) else { return false };
            let mut buf = [0u8; 4096];
            let Ok(n) = std::io::Read::read(&mut f, &mut buf) else { return false };
            let header = &buf[..n];

            match ext {
                "webp" => header.windows(4).any(|w| w == b"ANIM" || w == b"ANMF"),
                "png" => header.windows(4).any(|w| w == b"acTL"),
                "avif" => header.windows(4).any(|w| w == b"avis"),
                _ => false,
            }
        }
        _ => false,
    }
}
