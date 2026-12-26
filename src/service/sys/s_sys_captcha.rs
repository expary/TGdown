use crate::cache::CacheManager;
use crate::model::sys::args::acaptch::*;
use crate::service::prelude::*;
use captcha_rust::Captcha;

pub async fn get_captcha(VQuery(arg): VQuery<ClientInfo>) -> impl IntoResponse {
    if !APPCOFIG.system.captcha_enable {
        return ApiResponse::ok(CaptchaImage {
            captcha_on_off: false,
            uuid: 0,
            img: String::new(),
        });
    }
    let captcha = Captcha::new(5, 130, 40);
    let challenge = CaptchaCacheInfo {
        client_id: arg.client_id,
        cache_text: captcha.text,
    };
    let uuid = GID().await;
    if let Err(error) = CacheManager::instance().insert(uuid, challenge).await {
        tracing::error!(%error, "无法保存验证码");
        return ApiResponse::service_unavailable("Captcha unavailable");
    }
    ApiResponse::ok(CaptchaImage {
        captcha_on_off: true,
        uuid,
        img: captcha.base_img,
    })
}
