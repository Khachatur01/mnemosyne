//! Relational tables, typed query execution, entity dossiers, and
//! content-addressed attachments.

use mnemosyne_core::EntryId;
use mnemosyne_store::AttachmentMeta;
use mnemosyne_tables::{QuerySpec, RowId, TableSlug};

use super::MnemosyneService;
use crate::api_types::{
    AlterTableRequest, ArchiveRowQuery, ArchiveRowResponse, AttachmentParams,
    AttachmentUploadResponse, CreateTableRequest, DossierBacklinkedNoteView, DossierTableSliceView,
    EntityDossierResponse, EntryView, InsertRowRequest, ListTablesQuery, ListTablesResponse, Patch,
    TableQueryResponse, TableRowView, TableView, UpdateRowRequest,
};
use crate::error::ServerError;
use crate::service::MAX_FILE_BYTES;

impl MnemosyneService {
    pub async fn list_tables(
        &self,
        raw_token: Option<&str>,
        query: ListTablesQuery,
    ) -> Result<ListTablesResponse, ServerError> {
        self.authenticate(raw_token)?;
        let records = self.memory.list_tables(query.include_archived).await?;
        Ok(ListTablesResponse {
            tables: records.into_iter().map(TableView::from).collect(),
        })
    }

    pub async fn create_table(
        &self,
        raw_token: Option<&str>,
        request: CreateTableRequest,
    ) -> Result<TableView, ServerError> {
        self.authenticate(raw_token)?;
        let record = self.memory.create_table(request.into_schema()).await?;
        Ok(TableView::from(record))
    }

    pub async fn get_table(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
    ) -> Result<TableView, ServerError> {
        self.authenticate(raw_token)?;
        let record = self.memory.get_table(slug).await?;
        Ok(TableView::from(record))
    }

    pub async fn alter_table(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
        request: AlterTableRequest,
    ) -> Result<TableView, ServerError> {
        self.authenticate(raw_token)?;
        let record = self.memory.alter_table(slug, request.into_ops()).await?;
        Ok(TableView::from(record))
    }

    pub async fn archive_table(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
    ) -> Result<TableView, ServerError> {
        self.authenticate(raw_token)?;
        let record = self.memory.archive_table(slug).await?;
        Ok(TableView::from(record))
    }

    pub async fn insert_row(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
        request: InsertRowRequest,
    ) -> Result<TableRowView, ServerError> {
        self.authenticate(raw_token)?;
        let row = self
            .memory
            .insert_row(
                slug,
                request.cells,
                request.source.as_ref().map(|line| line.as_str()),
            )
            .await?;
        Ok(TableRowView::from(row))
    }

    pub async fn get_row(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
        row_id: &RowId,
    ) -> Result<TableRowView, ServerError> {
        self.authenticate(raw_token)?;
        let row = self.memory.get_row(slug, row_id).await?;
        Ok(TableRowView::from(row))
    }

    pub async fn update_row(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
        row_id: &RowId,
        request: UpdateRowRequest,
    ) -> Result<TableRowView, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        let source_patch = fields.source.map(|patch| match patch {
            Patch::Set(line) => Some(line.as_str().to_owned()),
            Patch::Clear => None,
        });
        let row = self
            .memory
            .update_row(
                slug,
                row_id,
                fields.cells,
                source_patch.as_ref().map(|opt| opt.as_deref()),
            )
            .await?;
        Ok(TableRowView::from(row))
    }

    pub async fn archive_row(
        &self,
        raw_token: Option<&str>,
        slug: &TableSlug,
        row_id: &RowId,
        query: ArchiveRowQuery,
    ) -> Result<ArchiveRowResponse, ServerError> {
        self.authenticate(raw_token)?;
        let report = self
            .memory
            .archive_row(slug, row_id, query.hard, query.force)
            .await?;
        Ok(ArchiveRowResponse {
            table_slug: report.table_slug,
            row_id: report.row_id,
            mode: report.mode,
            referencing_rows: report.referencing_rows,
        })
    }

    pub async fn query_tables(
        &self,
        raw_token: Option<&str>,
        spec: QuerySpec,
    ) -> Result<TableQueryResponse, ServerError> {
        self.authenticate(raw_token)?;
        let result = self.memory.query_tables(spec).await?;
        Ok(TableQueryResponse {
            columns: result.columns,
            rows: result.rows,
        })
    }

    pub async fn entity_dossier(
        &self,
        raw_token: Option<&str>,
        entry_id: &EntryId,
    ) -> Result<EntityDossierResponse, ServerError> {
        self.authenticate(raw_token)?;
        let dossier = self.memory.entity_dossier(entry_id).await?;
        let entry =
            EntryView::from_record(dossier.entry, dossier.outgoing_links, dossier.backlinks);

        let mut backlinked_notes = Vec::with_capacity(dossier.backlinked_notes.len());
        for note in dossier.backlinked_notes {
            let detail = self.memory.get_entry_detail(&note.entry.entry_id).await?;
            backlinked_notes.push(DossierBacklinkedNoteView {
                entry: EntryView::from_record(
                    detail.entry,
                    detail.outgoing_links,
                    detail.backlinks,
                ),
                link_kinds: note.link_kinds,
            });
        }

        let table_slices = dossier
            .table_slices
            .into_iter()
            .map(|slice| DossierTableSliceView {
                table: slice.schema,
                rows: slice.rows.into_iter().map(TableRowView::from).collect(),
            })
            .collect();

        Ok(EntityDossierResponse {
            entry,
            field_history: dossier.field_history,
            backlinked_notes,
            table_slices,
        })
    }

    pub async fn put_attachment(
        &self,
        raw_token: Option<&str>,
        params: AttachmentParams,
        header_mime: Option<&str>,
        bytes: &[u8],
    ) -> Result<AttachmentUploadResponse, ServerError> {
        self.authenticate(raw_token)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(ServerError::TooLarge(format!(
                "attachments are at most {} MiB",
                MAX_FILE_BYTES / 1024 / 1024
            )));
        }
        let mime = params
            .mime
            .as_ref()
            .map(|line| line.as_str())
            .or(header_mime);
        let meta = self.attachments.put_attachment(
            bytes,
            params.filename.as_ref().map(|line| line.as_str()),
            mime,
        )?;
        Ok(AttachmentUploadResponse::from(meta))
    }

    pub async fn get_attachment(
        &self,
        raw_token: Option<&str>,
        sha256: &str,
    ) -> Result<(Vec<u8>, AttachmentMeta), ServerError> {
        self.authenticate(raw_token)?;
        self.attachments
            .get_attachment(sha256)?
            .ok_or_else(|| ServerError::NotFound(format!("no attachment `{sha256}`")))
    }
}
