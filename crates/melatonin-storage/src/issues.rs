//! Album tag issues (docs/TAGGING_PLAN.md T4.4). Derived data: rewritten after every regroup.

use std::collections::HashMap;

use melatonin_core::issues::{AlbumIssue, IssueKind};
use melatonin_core::model::AlbumId;
use rusqlite::params;

use crate::{Db, Result};

impl Db {
    /// Replace all stored issues.
    pub fn replace_album_issues(&mut self, issues: &[(AlbumId, Vec<AlbumIssue>)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM album_issues", [])?;
        {
            let mut ins = tx.prepare_cached("INSERT INTO album_issues(album_id, kind, detail) VALUES (?1, ?2, ?3)")?;
            for (id, list) in issues {
                for i in list {
                    ins.execute(params![id.0, i.kind.as_str(), i.detail])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn album_issues(&self, album: &AlbumId) -> Result<Vec<AlbumIssue>> {
        let mut st = self
            .conn
            .prepare("SELECT kind, detail FROM album_issues WHERE album_id = ?1 ORDER BY rowid")?;
        let rows = st.query_map(params![album.0], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, detail) = row?;
            if let Some(kind) = IssueKind::parse(&kind) {
                out.push(AlbumIssue { kind, detail });
            }
        }
        Ok(out)
    }

    /// How many issues each album has (albums without any are absent). For the badges.
    pub fn album_issue_counts(&self) -> Result<HashMap<AlbumId, u32>> {
        let mut st = self
            .conn
            .prepare("SELECT album_id, count(*) FROM album_issues GROUP BY album_id")?;
        let rows = st.query_map([], |r| Ok((AlbumId(r.get(0)?), r.get::<_, u32>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_round_trip_and_are_replaced() {
        let mut db = Db::open_in_memory().unwrap();
        let (a, b) = (AlbumId("a".into()), AlbumId("b".into()));
        let i = |k, d: &str| AlbumIssue {
            kind: k,
            detail: d.into(),
        };
        db.replace_album_issues(&[
            (
                a.clone(),
                vec![i(IssueKind::MissingArtist, "x"), i(IssueKind::NumberGaps, "y")],
            ),
            (b.clone(), vec![]),
        ])
        .unwrap();
        assert_eq!(db.album_issues(&a).unwrap().len(), 2);
        assert_eq!(db.album_issues(&a).unwrap()[0].detail, "x");
        assert!(db.album_issues(&b).unwrap().is_empty());
        assert_eq!(db.album_issue_counts().unwrap().get(&a), Some(&2));
        db.replace_album_issues(&[]).unwrap();
        assert!(db.album_issue_counts().unwrap().is_empty());
    }
}
