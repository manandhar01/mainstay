//! Paged lists: `page` and `limit` in, `{records, stats}` out.

use serde::Serialize;

pub const DEFAULT_LIMIT: i64 = 20;
pub const MAX_LIMIT: i64 = 100;
/// No list is this long, and an unbounded page number would overflow the offset.
pub const MAX_PAGE: i64 = 100_000;
/// Longer search texts are cut to this many characters.
pub const MAX_SEARCH_CHARS: usize = 100;

/// The page asked for, brought within the limits above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub page: i64,
    pub limit: i64,
}

impl Page {
    pub fn new(page: Option<i64>, limit: Option<i64>) -> Self {
        Self {
            page: page.unwrap_or(1).clamp(1, MAX_PAGE),
            limit: limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
        }
    }

    pub fn offset(&self) -> i64 {
        (self.page - 1) * self.limit
    }

    pub fn stats(&self, total: i64) -> ListStats {
        ListStats {
            total,
            page: self.page,
            limit: self.limit,
            total_pages: (total + self.limit - 1) / self.limit,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ListStats {
    pub total: i64,
    pub page: i64,
    pub limit: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Paginated<T> {
    pub records: Vec<T>,
    pub stats: ListStats,
}

/// A `LIKE` pattern for rows that contain `text`, or `None` if there is nothing to
/// search for.
pub fn like_pattern(text: &str) -> Option<String> {
    let cut: String = text.trim().chars().take(MAX_SEARCH_CHARS).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| format!("%{}%", escape_like(cut)))
}

/// `text` for use inside a `LIKE` pattern: its `%`, `_` and `\` match themselves.
pub fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_and_limit_are_clamped() {
        let p = Page::new(Some(0), Some(1000));
        assert_eq!((p.page, p.limit, p.offset()), (1, MAX_LIMIT, 0));
        let p = Page::new(Some(3), Some(10));
        assert_eq!(p.offset(), 20);
        let p = Page::new(None, None);
        assert_eq!((p.page, p.limit), (1, DEFAULT_LIMIT));
        let p = Page::new(Some(i64::MAX), None);
        assert_eq!(p.page, MAX_PAGE);
        assert!(p.offset() > 0);
        assert_eq!(Page::new(Some(-5), Some(-5)).limit, 1);
    }

    #[test]
    fn total_pages_rounds_up() {
        let pages = |total| Page::new(None, Some(20)).stats(total).total_pages;
        assert_eq!((pages(0), pages(20), pages(21)), (0, 1, 2));
    }

    #[test]
    fn like_pattern_escapes_and_cuts() {
        assert_eq!(like_pattern("  "), None);
        assert_eq!(like_pattern(" rent ").as_deref(), Some("%rent%"));
        assert_eq!(like_pattern("50%_off").as_deref(), Some("%50\\%\\_off%"));
        assert_eq!(like_pattern("a\\b").as_deref(), Some("%a\\\\b%"));
        let long = like_pattern(&"न".repeat(500)).unwrap();
        assert_eq!(long.chars().count(), MAX_SEARCH_CHARS + 2);
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn schema_name() {
        assert_eq!(<ListStats as utoipa::ToSchema>::name(), "ListStats");
    }
}
