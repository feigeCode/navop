use crate::{TableInfo, TableObjectType};

pub(super) fn find_table(tables: &[TableInfo], name: &str) -> Result<TableInfo, String> {
    find_optional_table(tables, name).ok_or_else(|| format!("source table `{name}` does not exist"))
}

pub(super) fn find_optional_table(tables: &[TableInfo], name: &str) -> Option<TableInfo> {
    tables
        .iter()
        .find(|table| table.name == name)
        .or_else(|| {
            tables
                .iter()
                .find(|table| table.name.eq_ignore_ascii_case(name))
        })
        .cloned()
}

pub(super) fn ensure_plain_table(table: &TableInfo) -> Result<(), String> {
    if table.object_type == TableObjectType::Table {
        Ok(())
    } else {
        Err(format!(
            "table `{}` is not a plain transferable table",
            table.name
        ))
    }
}
