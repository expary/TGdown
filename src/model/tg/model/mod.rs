pub mod mtg_account;
pub mod mtg_app_config;
pub mod mtg_bot_chat;
pub mod mtg_download_template;
pub mod mtg_keyword_library;
pub mod mtg_proxy;
pub mod mtg_vaultdash_api;

/// SeaORM multiplies the zero-based page number by its size. Reject invalid
/// offsets here, including values that do not fit a signed SQLite offset.
fn pagination(
    params: &crate::model::prelude::PageParams,
) -> crate::common::error::Result<(u64, u64)> {
    let number = params.page_num.unwrap_or(1);
    let size = params.page_size.unwrap_or(10);
    if !(1..=200).contains(&size)
        || number
            .checked_sub(1)
            .and_then(|n| n.checked_mul(size))
            .is_none_or(|offset| offset > i64::MAX as u64)
    {
        return Err(crate::common::error::Error::bad_request(
            "页码必须从 1 开始且偏移量有效，每页限 1 到 200 条",
        ));
    }
    Ok((number, size))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pagination_accepts_ui_limits_and_rejects_bad_offsets() {
        use crate::model::prelude::PageParams;
        let page = |number, size| {
            super::pagination(&PageParams {
                page_num: Some(number),
                page_size: Some(size),
            })
        };
        assert_eq!(super::pagination(&PageParams::default()).unwrap(), (1, 10));
        for size in [1, 100, 200] {
            assert_eq!(page(2, size).unwrap(), (2, size));
        }
        for (number, size) in [(0, 10), (1, 0), (1, 201), (u64::MAX, 200), (u64::MAX, 1)] {
            assert!(page(number, size).is_err());
        }
    }
}
