//! `further/security.md`.

use laravel_duckdb::{ByteSize, ConnectionConfig};

pub fn opened_up() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .allow_external_access()
        .unlock_configuration()
        .max_temp_directory_size(ByteSize::gigabytes(20))
}
