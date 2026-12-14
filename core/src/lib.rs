//! Ядро файлового менеджера «Стрела»: чтение каталогов, файловые операции
//! в фоновых потоках с прогрессом и отменой. Не зависит от GUI.

pub mod archive;
pub mod backup;
pub mod cleanup;
pub mod dircmp;
pub mod dirsize;
pub mod diskmap;
pub mod drives;
pub mod duplicates;
pub mod guard;
pub mod jobs;
pub mod journal;
pub mod listing;
pub mod remote;
pub mod remove;
pub mod rename;
pub mod robocopy;
pub mod search;
mod staging;
pub mod sunburst;
pub mod sys;
pub mod textfile;
pub mod throttle;
pub mod tools;
pub mod treemap;
pub mod undo;
pub mod util;

pub use dirsize::{dir_size, DirSize, SizeQueue, SizeUpdate};
pub use drives::{list_drives, Drive};
pub use jobs::{
    Answer, Conflict, CopyOptions, Finished, IoPriority, Job, JobKind, JobManager, JobSpec, JobState, Question,
};
pub use journal::{Pending, Store};
pub use listing::{list_dir, Entry, SortKey};
pub use search::{Found, NameMatcher, Search};
pub use sys::DiskKind;
pub use undo::{UndoEntry, UndoOp, UndoStack};
pub use util::{format_size, format_time, unique_name};
