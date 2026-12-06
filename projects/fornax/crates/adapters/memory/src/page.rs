//! Paging a set of rows the memory adapters have already ordered.
//!
//! `limit`/`offset` on the storage ports mean "the tail of this order", so a caller that
//! asks for one page must not receive the whole collection. The Postgres adapters put the
//! two numbers in the query; these in-process collections cannot, so the same window is
//! applied after the ordering — in one place, so every port pages the same way.

/// Skip `offset` rows, then keep at most `limit`.
pub(crate) fn window<T>(rows: Vec<T>, offset: Option<usize>, limit: Option<usize>) -> Vec<T> {
    let start = offset.unwrap_or(0).min(rows.len());
    let end = match limit {
        Some(limit) => start.saturating_add(limit).min(rows.len()),
        None => rows.len(),
    };
    rows.into_iter().skip(start).take(end - start).collect()
}

#[cfg(test)]
mod tests {
    use super::window;

    #[test]
    fn a_window_is_taken_from_the_order_it_was_given() {
        let rows = vec![1, 2, 3, 4, 5];
        assert_eq!(window(rows.clone(), None, None), rows);
        assert_eq!(window(rows.clone(), None, Some(2)), vec![1, 2]);
        assert_eq!(window(rows.clone(), Some(2), Some(2)), vec![3, 4]);
        // A page past the end is empty, not a panic and not the whole collection.
        assert_eq!(window(rows.clone(), Some(9), Some(2)), Vec::<i32>::new());
        assert_eq!(window(rows, Some(3), None), vec![4, 5]);
    }
}
