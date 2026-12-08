//! Ядро файлового менеджера «Стрела»: чтение каталогов, файловые операции
//! в фоновых потоках с прогрессом и отменой. Не зависит от GUI.

pub mod dirsize;
pub mod drives;
pub mod jobs;
pub mod listing;
pub mod robocopy;
pub mod search;
pub mod util;

pub use dirsize::{dir_size, DirSize, SizeQueue, SizeUpdate};
pub use drives::{list_drives, Drive};
pub use jobs::{Conflict, Job, JobKind, JobManager, JobState};
pub use listing::{list_dir, Entry, SortKey};
pub use search::{Found, NameMatcher, Search};
pub use util::{format_size, format_time, unique_name};
