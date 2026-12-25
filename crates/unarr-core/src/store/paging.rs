//! Paging as the compatible API exposes it: 1-based page, page size, a sort
//! key validated against a per-endpoint list, and a direction.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paging {
    pub page: i64,
    pub page_size: i64,
    pub sort_key: String,
    pub descending: bool,
}

impl Paging {
    /// Resolve a request's paging parameters the way the originals do: an
    /// unknown sort key falls back to `default_key`, and a missing direction
    /// is descending whatever the endpoint's nominal default (the originals
    /// fill the direction in before applying that default). The page and its
    /// size are kept as asked, below one included: the originals echo them.
    pub fn resolve(
        page: Option<i64>,
        page_size: Option<i64>,
        sort_key: Option<&str>,
        descending: Option<bool>,
        allowed_keys: &[&str],
        default_key: &str,
    ) -> Paging {
        let sort_key = sort_key
            .and_then(|k| allowed_keys.iter().find(|a| a.eq_ignore_ascii_case(k)))
            .map(|a| a.to_string())
            .unwrap_or_else(|| default_key.to_string());
        Paging {
            page: page.unwrap_or(1),
            page_size: page_size.unwrap_or(10),
            sort_key,
            descending: descending.unwrap_or(true),
        }
    }

    /// `PagingOffset`: a page below one is the first. In a query a negative
    /// size is no limit, so `pageSize=-1` lists everything, and a negative
    /// offset is none (SQLite's rules, and so the originals').
    pub fn offset(&self) -> i64 {
        (self.page - 1).max(0).saturating_mul(self.page_size)
    }

    pub fn direction_sql(&self) -> &'static str {
        if self.descending {
            "DESC"
        } else {
            "ASC"
        }
    }

    /// Slice an in-memory list to this page as `LIMIT` and `OFFSET` would,
    /// for a list the originals read a page of from the database: a
    /// negative size is no limit. No `as usize`: on a 32-bit build a page
    /// size past 2^32 would wrap, and the end before the start.
    pub fn slice<T: Clone>(&self, items: &[T]) -> Vec<T> {
        self.cut(items, usize::try_from(self.page_size).unwrap_or(usize::MAX))
    }

    /// The same for a list the originals hold in memory too (the queue):
    /// `Skip` and `Take`, to which a negative number is none.
    pub fn slice_taken<T: Clone>(&self, items: &[T]) -> Vec<T> {
        let size = self.page_size.max(0);
        self.cut(items, usize::try_from(size).unwrap_or(usize::MAX))
    }

    fn cut<T: Clone>(&self, items: &[T], size: usize) -> Vec<T> {
        let start = usize::try_from(self.offset().max(0))
            .unwrap_or(usize::MAX)
            .min(items.len());
        items[start..start.saturating_add(size).min(items.len())].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Page sizes a `usize` of 32 bits does not hold, or holds with no room
    /// for the offset: the whole list, and past its end nothing.
    #[test]
    fn slices_with_page_sizes_past_32_bits() {
        let items = [1, 2, 3];
        let page = |page, page_size| Paging {
            page,
            page_size,
            sort_key: String::new(),
            descending: false,
        };
        assert_eq!(page(1, (1 << 32) + 1).slice(&items), vec![1, 2, 3]);
        assert_eq!(page(1, u32::MAX as i64).slice(&items), vec![1, 2, 3]);
        assert_eq!(page(2, 2).slice(&items), vec![3]);
        assert!(page(2, u32::MAX as i64).slice(&items).is_empty());
        assert!(page(2, (1 << 32) + 1).slice(&items).is_empty());
    }

    /// Below one: the values are echoed and the first page is read. A
    /// negative size lists everything, but nothing of the queue.
    #[test]
    fn keeps_a_page_and_a_size_below_one() {
        let p = Paging::resolve(Some(0), Some(-1), None, None, &["date"], "date");
        assert_eq!((p.page, p.page_size, p.offset()), (0, -1, 0));
        assert_eq!(p.slice(&[1, 2, 3]), vec![1, 2, 3]);
        assert!(p.slice_taken(&[1, 2, 3]).is_empty());
        let p = Paging::resolve(None, Some(0), None, None, &["date"], "date");
        assert!(p.slice(&[1, 2, 3]).is_empty());
        let p = Paging::resolve(Some(-3), Some(2), None, None, &["date"], "date");
        assert_eq!((p.page, p.offset()), (-3, 0));
        assert_eq!(p.slice(&[1, 2, 3]), vec![1, 2]);
        let p = Paging::resolve(Some(2), Some(-1), None, None, &["date"], "date");
        assert_eq!(p.offset(), -1);
    }

    #[test]
    fn resolves_like_the_originals() {
        let p = Paging::resolve(
            None,
            Some(20),
            Some("airDateUtc"),
            Some(true),
            &["episodes.airDateUtc", "series.sortTitle"],
            "episodes.airDateUtc",
        );
        assert_eq!(p.page, 1);
        assert_eq!(p.sort_key, "episodes.airDateUtc");
        assert!(p.descending);
        let p = Paging::resolve(
            Some(2),
            Some(10),
            Some("SERIES.SORTTITLE"),
            None,
            &["series.sortTitle"],
            "date",
        );
        assert_eq!(p.sort_key, "series.sortTitle");
        assert_eq!(p.offset(), 10);
        assert!(p.descending);
        assert_eq!(p.slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), vec![11, 12]);
    }
}
