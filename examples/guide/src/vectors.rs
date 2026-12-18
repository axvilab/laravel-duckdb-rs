//! `guide/vectors.md`.

use laravel_duckdb as duck;

#[derive(Debug, duck::FromRow, duck::IntoRow)]
pub struct DocumentEmbedding {
    pub document_id: i64,
    pub embedding: Vec<f32>,
}

pub async fn store(document_id: i64, embedding: Vec<f32>) -> duck::Result<()> {
    duck::append("document_embeddings", [DocumentEmbedding { document_id, embedding }]).await
}

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Similar {
    pub document_id: i64,
    pub distance: f32,
}

pub async fn similar(embedding: Vec<f32>) -> duck::Result<Vec<Similar>> {
    duck::query!(
        "SELECT document_id, array_cosine_distance(embedding, {embedding}) AS distance
         FROM document_embeddings
         ORDER BY distance
         LIMIT 10"
    )
    .heavy()
    .select_as::<Similar>()
    .await
}

pub async fn similar_to_document(document_id: i64) -> duck::Result<Vec<Similar>> {
    duck::query!(
        "SELECT other.document_id, array_cosine_distance(other.embedding, this.embedding) AS distance
         FROM document_embeddings this
         JOIN document_embeddings other ON other.document_id <> this.document_id
         WHERE this.document_id = {document_id}
         ORDER BY distance
         LIMIT 10"
    )
    .heavy()
    .select_as::<Similar>()
    .await
}

pub async fn load_vector_index() -> duck::Result<()> {
    let rows = duck::query!("SELECT document_id, embedding FROM document_embeddings")
        .heavy()
        .select_as::<DocumentEmbedding>()
        .await?;
    let vectors = duck::connection("vectors")?;
    duck::query!(
        vectors.clone(),
        "CREATE OR REPLACE TABLE document_embeddings (document_id BIGINT NOT NULL, embedding FLOAT[384] NOT NULL)"
    )
    .statement()
    .await?;
    vectors.append("document_embeddings", rows).await?;
    vectors.flush().await?;
    duck::query!(
        vectors,
        "CREATE INDEX document_embeddings_hnsw ON document_embeddings USING HNSW (embedding) WITH (metric = 'cosine')"
    )
    .statement()
    .await?;

    Ok(())
}

pub async fn similar_with_index(embedding: Vec<f32>) -> duck::Result<Vec<Similar>> {
    duck::query!(
        duck::connection("vectors")?,
        "SELECT document_id, array_cosine_distance(embedding, {embedding}) AS distance
         FROM document_embeddings
         ORDER BY distance
         LIMIT 10"
    )
    .select_as::<Similar>()
    .await
}
