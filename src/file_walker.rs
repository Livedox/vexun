use crate::{FileData, FileType};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct FileDesc {
    pub name: String,
    pub path: String,
    pub r#type: FileType,
}

pub fn spawn_file_worker(
    dirs: Vec<PathBuf>,
) -> (std::thread::JoinHandle<()>, flume::Receiver<FileDesc>) {
    let (tx, rx) = flume::unbounded();
    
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

                let Some(file_name) = file.file_name().to_str() else { continue };
                let Some(file_path) = file.path().to_str() else { continue };

                let file_type = if file_name.ends_with(".svg") {
                    FileType::Image
                } else {
                    let Ok(Some(kind)) = infer::get_from_path(file.path()) else {
                        continue;
                    };
                    match kind.matcher_type() {
                        infer::MatcherType::Audio => FileType::Audio,
                        infer::MatcherType::Video => FileType::Video,
                        infer::MatcherType::Image => FileType::Image,
                        _ => FileType::Other,
                    }
                };

                if skip_other_file && file_type == FileType::Other {
                    continue;
                }

                let data = FileDesc {
                    name: file_name.into(),
                    path: file_path.into(),
                    r#type: file_type,
                };

                if tx.send(data).is_err() {
                    break 'outer;
                }
            }
        }
    }), rx)
}