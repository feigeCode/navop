use gpui::Context;

use super::TableTransferWindow;
use crate::db_object_selector::{
    DbObjectSelectorControls, TargetConnectionControls, TargetStringControls, policy_for_connection,
};

impl TableTransferWindow {
    pub(super) fn source_controls(&self, cx: &Context<Self>) -> DbObjectSelectorControls {
        let connection = self.source_connection_controls();
        DbObjectSelectorControls {
            policy: policy_for_connection(&connection, cx),
            connection,
            database: Some(self.source_database_controls()),
            schema: Some(self.source_schema_controls()),
            table: None,
            column: None,
        }
    }

    pub(super) fn target_controls(&self, cx: &Context<Self>) -> DbObjectSelectorControls {
        let connection = self.target_connection_controls();
        DbObjectSelectorControls {
            policy: policy_for_connection(&connection, cx),
            connection,
            database: Some(self.target_database_controls()),
            schema: Some(self.target_schema_controls()),
            table: None,
            column: None,
        }
    }

    pub(super) fn source_connection_controls(&self) -> TargetConnectionControls {
        TargetConnectionControls {
            select: self.source_connection_select.clone(),
            fallback: self.source_connection_id.clone(),
        }
    }

    pub(super) fn target_connection_controls(&self) -> TargetConnectionControls {
        TargetConnectionControls {
            select: self.target_connection_select.clone(),
            fallback: self.target_connection_id.clone(),
        }
    }

    pub(super) fn source_database_controls(&self) -> TargetStringControls {
        TargetStringControls {
            select: self.source_database_select.clone(),
            fallback: self.source_database.clone(),
        }
    }

    pub(super) fn target_database_controls(&self) -> TargetStringControls {
        TargetStringControls {
            select: self.target_database_select.clone(),
            fallback: self.target_database.clone(),
        }
    }

    pub(super) fn source_schema_controls(&self) -> TargetStringControls {
        TargetStringControls {
            select: self.source_schema_select.clone(),
            fallback: self.source_schema.clone(),
        }
    }

    pub(super) fn target_schema_controls(&self) -> TargetStringControls {
        TargetStringControls {
            select: self.target_schema_select.clone(),
            fallback: self.target_schema.clone(),
        }
    }
}
