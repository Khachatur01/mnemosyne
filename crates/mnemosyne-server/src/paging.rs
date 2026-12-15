//! Paging for every list the API returns. A request names where to start
//! (`offset`) and how many items it wants (`limit`); the answer carries a
//! [`PageInfo`] saying where the next page starts, if there is one.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The largest page any list returns.
pub const MAX_PAGE_SIZE: usize = 500;
/// How far into a list a page may start; deeper lists are searched or
/// filtered instead.
pub const MAX_PAGE_OFFSET: usize = 10_000;

/// How many items one page holds: 1 to [`MAX_PAGE_SIZE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "usize", into = "usize")]
pub struct PageSize(usize);

impl PageSize {
    pub fn new(size: usize) -> Result<Self, PageError> {
        if (1..=MAX_PAGE_SIZE).contains(&size) {
            Ok(Self(size))
        } else {
            Err(PageError(format!(
                "`limit` must be from 1 to {MAX_PAGE_SIZE}, not {size}"
            )))
        }
    }

    pub fn get(self) -> usize {
        self.0
    }
}

impl TryFrom<usize> for PageSize {
    type Error = PageError;

    fn try_from(size: usize) -> Result<Self, Self::Error> {
        Self::new(size)
    }
}

impl From<PageSize> for usize {
    fn from(size: PageSize) -> Self {
        size.0
    }
}

/// Where a page starts: 0 to [`MAX_PAGE_OFFSET`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "usize", into = "usize")]
pub struct PageOffset(usize);

impl PageOffset {
    pub fn new(offset: usize) -> Result<Self, PageError> {
        if offset <= MAX_PAGE_OFFSET {
            Ok(Self(offset))
        } else {
            Err(PageError(format!(
                "`offset` must be at most {MAX_PAGE_OFFSET}, not {offset}"
            )))
        }
    }

    pub fn get(self) -> usize {
        self.0
    }
}

impl TryFrom<usize> for PageOffset {
    type Error = PageError;

    fn try_from(offset: usize) -> Result<Self, Self::Error> {
        Self::new(offset)
    }
}

impl From<PageOffset> for usize {
    fn from(offset: PageOffset) -> Self {
        offset.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageError(String);

impl fmt::Display for PageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PageError {}

/// Which page an answer holds, and where the next one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageInfo {
    pub offset: usize,
    pub limit: usize,
    /// The `offset` of the next page; absent on the last one.
    pub next_offset: Option<usize>,
}

/// One requested page, with the list's own default size filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    offset: usize,
    limit: usize,
}

impl Page {
    pub fn new(offset: Option<PageOffset>, limit: Option<PageSize>, default_limit: usize) -> Self {
        Self {
            offset: offset.map_or(0, PageOffset::get),
            limit: limit.map_or(default_limit, PageSize::get),
        }
    }

    /// How many items to read from the start of the list to fill this page
    /// and know whether another follows.
    pub fn read_up_to(&self) -> usize {
        self.offset + self.limit + 1
    }

    /// Cuts this page out of `items`, which start at the beginning of the
    /// list and hold at least [`Self::read_up_to`] items when more follow.
    pub fn cut<T>(&self, items: Vec<T>) -> (Vec<T>, PageInfo) {
        let more = items.len() > self.offset + self.limit;
        let page: Vec<T> = items
            .into_iter()
            .skip(self.offset)
            .take(self.limit)
            .collect();
        (
            page,
            PageInfo {
                offset: self.offset,
                limit: self.limit,
                next_offset: more.then_some(self.offset + self.limit),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_say_where_the_next_one_starts() {
        let page = Page::new(PageOffset::new(2).ok(), PageSize::new(2).ok(), 50);
        assert_eq!(page.read_up_to(), 5);
        let (items, info) = page.cut((0..5).collect::<Vec<_>>());
        assert_eq!(items, [2, 3]);
        assert_eq!(info.next_offset, Some(4));
        let (items, info) = page.cut((0..4).collect::<Vec<_>>());
        assert_eq!(items, [2, 3]);
        assert_eq!(info.next_offset, None, "nothing after the page");
        let (items, info) = Page::new(None, None, 50).cut(vec![1]);
        assert_eq!((items, info.limit, info.next_offset), (vec![1], 50, None));
    }

    #[test]
    fn sizes_and_offsets_out_of_range_do_not_parse() {
        assert!(serde_json::from_value::<PageSize>(serde_json::json!(0)).is_err());
        assert!(serde_json::from_value::<PageSize>(serde_json::json!(501)).is_err());
        assert!(serde_json::from_value::<PageOffset>(serde_json::json!(10_001)).is_err());
        assert!(serde_json::from_value::<PageOffset>(serde_json::json!(-1)).is_err());
        assert_eq!(
            serde_json::from_value::<PageSize>(serde_json::json!(20))
                .unwrap()
                .get(),
            20
        );
    }
}
