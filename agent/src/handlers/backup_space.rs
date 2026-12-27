use crate::snapshot::export::human;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

const GIB: u64 = 1 << 30;
const LOOK_EVERY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub struct Room {
    pub free: u64,
    pub total: u64,
}

impl Room {
    fn reserve(&self) -> u64 {
        (self.total / 20).clamp(GIB, 2 * GIB)
    }
}

pub fn room(path: &Path) -> Option<Room> {
    let there = path.ancestors().find(|p| p.exists())?;
    let s = nix::sys::statvfs::statvfs(there).ok()?;
    let unit = s.fragment_size();
    Some(Room { free: s.blocks_available() * unit, total: s.blocks() * unit })
}

pub struct Space {
    folders: Vec<PathBuf>,
    look: fn(&Path) -> Option<Room>,
}

impl Space {
    pub fn new(folders: Vec<PathBuf>) -> Self {
        Space { folders, look: room }
    }

    #[cfg(test)]
    pub fn seen_by(folders: Vec<PathBuf>, look: fn(&Path) -> Option<Room>) -> Self {
        Space { folders, look }
    }

    pub fn shortage(&self) -> Option<String> {
        self.folders.iter().filter_map(|f| (self.look)(f)).find(|r| r.free < r.reserve()).map(|r| {
            format!(
                "There is not enough free disk space for a backup: {} are free and at least {} have to be. \
                 Nothing was backed up, and the backups you keep are still there.",
                human(r.free),
                human(r.reserve())
            )
        })
    }

    fn almost_full(&self) -> Option<u64> {
        self.folders.iter().filter_map(|f| (self.look)(f)).find(|r| r.free < r.reserve() / 2).map(|r| r.free)
    }

    pub async fn guard<T>(&self, work: impl Future<Output = T>) -> Result<T, u64> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return Ok(done),
                _ = tokio::time::sleep(LOOK_EVERY) => {
                    if let Some(free) = self.almost_full() {
                        return Err(free);
                    }
                }
            }
        }
    }
}

pub fn stopped(free: u64) -> String {
    format!(
        "The backup was stopped because the disk was almost full ({} left). \
         What it had written was removed, and the older backups are still there.",
        human(free)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plenty(_: &Path) -> Option<Room> {
        Some(Room { free: 50 * GIB, total: 100 * GIB })
    }
    fn low(_: &Path) -> Option<Room> {
        Some(Room { free: GIB + GIB / 2, total: 100 * GIB })
    }
    fn full(_: &Path) -> Option<Room> {
        Some(Room { free: GIB / 4, total: 10 * GIB })
    }

    #[test]
    fn a_backup_needs_a_reserve_of_free_space() {
        let on = |look| Space::seen_by(vec![PathBuf::from("/x")], look);
        assert_eq!(on(plenty).shortage(), None);
        let said = on(low).shortage().unwrap();
        assert!(said.contains("1.5 GiB are free") && said.contains("2.0 GiB have to be"), "{said}");
        assert_eq!(Room { free: 0, total: 8 * GIB }.reserve(), GIB);
        assert!(on(low).almost_full().is_none());
        assert!(on(full).almost_full().is_some());
        assert!(Space::seen_by(vec![], full).shortage().is_none());
    }

    #[test]
    fn a_folder_that_is_not_there_yet_is_measured_where_it_would_be() {
        let dir = tempfile::tempdir().unwrap();
        assert!(room(&dir.path().join("a/b")).unwrap().total > 0);
    }

    #[tokio::test]
    async fn work_is_cut_off_when_the_disk_fills_up_and_left_alone_otherwise() {
        let on = |look| Space::seen_by(vec![PathBuf::from("/x")], look);
        assert_eq!(on(full).guard(async { 7 }).await, Ok(7));
        let endless = std::future::pending::<()>();
        assert_eq!(on(full).guard(endless).await, Err(GIB / 4));
        let slow = async {
            tokio::time::sleep(LOOK_EVERY * 3).await;
            1
        };
        assert_eq!(on(low).guard(slow).await, Ok(1));
    }
}
