use crate::service::prelude::*;
use base64::{engine::general_purpose, Engine};
use tokio::{fs, io::AsyncWriteExt};

pub async fn save_base64_img(base64_data: &str, folder: &str) -> Result<(String, String)> {
    let cleaned_str = remove_prefix(base64_data);
    let server_config = APPCOFIG.server.clone();
    let now = chrono::Local::now();

    let file_path_t = format!(
        "{}/{}/{}",
        server_config.static_dir,
        folder,
        now.format("%Y-%m")
    );
    fs::create_dir_all(&file_path_t).await?;

    let fid = GID().await;
    let file_name = format!("{}_{}.png", now.format("%d"), fid);
    let file_path = format!("{}/{}", file_path_t, file_name);

    let decoded_data = general_purpose::STANDARD.decode(cleaned_str)?;
    let mut file = fs::File::create(&file_path).await?;
    file.write_all(&decoded_data).await?;

    let static_dir = strip_data_prefix(&server_config.static_dir);
    let url_path = format!(
        "{}/{}/{}/{}/{}",
        server_config.domainname,
        static_dir,
        folder,
        now.format("%Y-%m"),
        file_name
    );
    let no_domain_path = format!(
        "{}/{}/{}/{}",
        static_dir,
        folder,
        now.format("%Y-%m"),
        file_name
    );

    Ok((url_path, no_domain_path))
}

fn remove_prefix(s: &str) -> &str {
    if let Some(send) = s.strip_prefix("data:image/png;base64,") {
        send
    } else {
        s
    }
}

fn strip_data_prefix(path: &str) -> &str {
    path.strip_prefix("data/").unwrap_or(path)
}
