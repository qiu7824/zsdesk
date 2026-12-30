//! Shared name matches for one volume and one query. A path-dependent
//! predicate is always evaluated again for each full path.
use crate::query::{Probe, Query};
use std::sync::atomic::{AtomicU8, Ordering};

pub struct NameProbes<'q> {
    query: &'q Query,
    cells: Vec<AtomicU8>,
}

impl<'q> NameProbes<'q> {
    pub fn new(query: &'q Query, names: usize, rows: usize) -> Self {
        // Unique names would write an atomic only to discard it after one
        // lookup. Both in-memory and mapped catalogs use the same cutoff.
        let mut cells = Vec::new();
        let n = names.div_ceil(2);
        if names < rows.saturating_mul(7) / 8 && cells.try_reserve_exact(n).is_ok() {
            cells.resize_with(n, || AtomicU8::new(0));
        }
        Self { query, cells }
    }

    /// Two bits per (name ID, file/directory) pair. IDs belong to this
    /// volume only. Racing workers compute the same immutable result.
    #[inline]
    pub fn get<'n>(&self, id: usize, dir: bool, name: impl FnOnce() -> &'n str) -> Probe {
        let Some(cell) = self.cells.get(id / 2) else {
            return self.query.probe(name(), dir);
        };
        let shift = (id % 2) * 4 + usize::from(dir) * 2;
        match (cell.load(Ordering::Relaxed) >> shift) & 3 {
            1 => Probe::No,
            2 => Probe::Yes,
            3 => Probe::Path,
            _ => {
                let result = self.query.probe(name(), dir);
                let code = match result {
                    Probe::No => 1,
                    Probe::Yes => 2,
                    Probe::Path => 3,
                };
                cell.fetch_or(code << shift, Ordering::Relaxed);
                result
            }
        }
    }

    #[cfg(windows)]
    pub fn indexed(&self, index: &crate::metadata::Index, row: u32) -> Probe {
        let id = index.name[row as usize];
        self.get(id as usize, index.is_dir(row), || index.names.folded(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unique_catalog_allocates_no_memo_table() {
        let query = Query::parse("file: ext:rs", false).unwrap();
        let probes = NameProbes::new(&query, 1_000_000, 1_000_000);
        assert!(probes.cells.is_empty());
        assert_eq!(probes.get(123, false, || "lib.rs"), Probe::Yes);
        assert_eq!(probes.get(123, true, || "lib.rs"), Probe::No);
    }

    #[test]
    fn repeated_names_do_not_cross_kinds_or_cache_a_specific_path() {
        let query = Query::parse("file: ext:rs path:src", false).unwrap();
        let probes = NameProbes::new(&query, 3, 50);
        assert_eq!(probes.cells.len(), 2);
        for (id, name, file) in [
            (0, "lib.rs", Probe::Path),
            (1, "a.txt", Probe::No),
            (2, "b.rs", Probe::Path),
        ] {
            assert_eq!(probes.get(id, false, || name), file);
            assert_eq!(probes.get(id, true, || name), Probe::No);
            assert_eq!(probes.get(id, false, || panic!("cached file")), file);
            assert_eq!(
                probes.get(id, true, || panic!("cached directory")),
                Probe::No
            );
        }
        assert!(query.matches("lib.rs", false, r"c:\src\lib.rs"));
        assert!(!query.matches("lib.rs", false, r"c:\build\lib.rs"));
    }

    #[test]
    #[ignore = "One million synthetic names, no filesystem access"]
    fn million_name_scan() {
        let names = (0..100_000)
            .map(|i| format!("工程资料-{i:05}-project-设计图纸.docx"))
            .collect::<Vec<_>>();
        for (expr, pinyin, expected) in [
            ("project", false, 1_000_000),
            ("notpresent", false, 0),
            ("sjtz", true, 1_000_000),
        ] {
            let query = Query::parse(expr, pinyin).unwrap();
            let probes = NameProbes::new(&query, 1_000_000, 1_000_000);
            let mut samples = vec![];
            for _ in 0..5 {
                let start = std::time::Instant::now();
                let mut found = 0;
                for (id, name) in names.iter().cycle().take(1_000_000).enumerate() {
                    if probes.get(id, false, || std::hint::black_box(name.as_str())) == Probe::Yes {
                        found += 1;
                    }
                }
                assert_eq!(found, expected);
                samples.push(start.elapsed().as_micros());
            }
            samples.sort_unstable();
            println!("query={expr} hits={expected} median_us={}", samples[2]);
        }
    }
}
