use crate::common::ser::{i64_to_string, option_string_or_i64};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgVaultDashApiProfile {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    pub name: String,
    #[serde(flatten)]
    pub config: TgVaultDashApi,
}

impl TgVaultDashApiProfile {
    pub fn masked(mut self) -> Self {
        if !self.config.upload_key.is_empty() {
            self.config.upload_key = TgVaultDashApi::MASKED_KEY.into();
        }
        self
    }
}

#[derive(Debug, Deserialize, validator::Validate)]
pub struct TgVaultDashApiSave {
    #[serde(default, with = "option_string_or_i64")]
    pub id: Option<i64>,
    pub name: String,
    #[serde(flatten)]
    pub config: TgVaultDashApi,
}

#[derive(Debug, Deserialize, validator::Validate)]
pub struct TgVaultDashApiId {
    #[serde(with = "i64_to_string")]
    pub id: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TgVaultDashApi {
    pub url: String,
    pub warehouse_id: u64,
    pub upload_key: String,
    pub auto_share: bool,
    pub auto_publish: bool,
    pub categories: Vec<String>,
    pub target_ids: Vec<String>,
    pub main_photo_count: u8,
}

impl std::fmt::Debug for TgVaultDashApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TgVaultDashApi")
            .field("warehouse_id", &self.warehouse_id)
            .finish_non_exhaustive()
    }
}

impl Default for TgVaultDashApi {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:9034/tgBot/importTgMessages".into(),
            warehouse_id: 0,
            upload_key: String::new(),
            auto_share: false,
            auto_publish: false,
            categories: Vec::new(),
            target_ids: Vec::new(),
            main_photo_count: 0,
        }
    }
}

impl TgVaultDashApi {
    pub const MASKED_KEY: &'static str = "********";

    pub fn validate(&self) -> Result<(), String> {
        let valid_url = reqwest::Url::parse(self.url.trim()).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path().ends_with("/importTgMessages")
        });
        if !valid_url || self.url.len() > 2048 {
            return Err(
                "入库 API 请填写完整的 HTTP(S) importTgMessages 地址，不含凭据、参数和片段".into(),
            );
        }
        if self.warehouse_id == 0 || self.warehouse_id > 9_007_199_254_740_991 {
            return Err("入库 API 的仓库编号必须为有效正整数".into());
        }
        let key = self.upload_key.trim();
        if key.is_empty() || key.len() > 512 || !key.bytes().all(|c| (33..=126).contains(&c)) {
            return Err("请填写有效的仓库接口密钥".into());
        }
        let unique_categories: std::collections::HashSet<_> = self.categories.iter().collect();
        let target_ids = self
            .target_ids
            .iter()
            .map(|id| id.parse::<u64>())
            .collect::<Result<Vec<_>, _>>();
        let valid_targets = target_ids.is_ok_and(|ids| {
            ids.iter().all(|id| *id > 0 && *id <= 9_007_199_254_740_991)
                && ids.iter().collect::<std::collections::HashSet<_>>().len() == ids.len()
        });
        if self.categories.len() > 100
            || unique_categories.len() != self.categories.len()
            || self.categories.iter().any(|s| {
                s.trim() != s || s.is_empty() || s.starts_with('#') || s.chars().count() > 32
            })
            || self.target_ids.len() > 100
            || !valid_targets
            || self.main_photo_count > 10
        {
            return Err(
                "请检查入库分类、目标编号或主帖图片数量，分类和目标各最多 100 项且不能重复".into(),
            );
        }
        if self.auto_publish && self.categories.is_empty() && self.target_ids.is_empty() {
            return Err("自动发布需要指定 VaultDash 分类或发布目标编号".into());
        }
        Ok(())
    }
}
