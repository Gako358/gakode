pub(crate) fn date_from_at(at: u64) -> String {
    chrono::DateTime::from_timestamp_millis(at as i64)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).expect("epoch is valid"))
        .format("%Y-%m-%d")
        .to_string()
}

pub(crate) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}
