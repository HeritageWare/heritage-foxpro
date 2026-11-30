//! PRG data commands operating on the current work area and its disk snapshot.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::data_session::{
    DataSession, TableUpdate,
    buffering::Changes,
    file_alias,
    storage::{DiskTable, read},
};
use crate::{dbf, sql};

use super::browse::{BrowseEdit, browse_writable, write_browse_cell};
use super::standard_functions::{AreaOptions, Args, array_value, character, from_array_value};
use super::stdlib::filesys;
use super::stdlib::xml_cursor::{
    self, CursorCell, CursorColumn, CursorData, CursorType, VfpDate, XmlOptions,
};
use super::syntax::{self, Expr, ExprKind, FieldDefinition, Mutation, Value};
use super::{
    Error, Runtime, Table, WorkArea, decode_windows_1252, encode_windows_1252, finite, truth,
};

pub(super) struct TablePath {
    pub(super) database: Option<PathBuf>,
    pub(super) file: Option<PathBuf>,
}

pub(super) struct ScanRow {
    pub(super) area: u16,
    pub(super) position: usize,
    pub(super) image: Arc<super::WorkArea>,
}

pub(super) enum Edit<'a> {
    Append,
    Insert(&'a [String], &'a [Expr]),
    AddColumn(&'a FieldDefinition),
    Replace(&'a [(String, Expr)], Option<&'a Expr>),
    Mark(bool, Option<&'a Expr>),
    Pack,
    Gather(Vec<(String, Value)>),
    AppendRows(Vec<Vec<(usize, Value)>>),
    Zap(&'a super::stdlib::commands::ZapSpec),
    Browse(&'a str, BrowseEdit<'a>),
}

#[derive(Clone, Copy)]
pub(super) enum Navigation {
    First,
    Last,
    Skip(i32),
    Count,
}

impl Navigation {
    fn command(self) -> &'static str {
        match self {
            Self::First => "GO TOP",
            Self::Last => "GO BOTTOM",
            Self::Skip(_) => "SKIP",
            Self::Count => "COUNT",
        }
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn area_options(&self, number: u16, area: &WorkArea) -> Option<&AreaOptions> {
        self.standard
            .area_options
            .get(&number)
            .filter(|options| options.open_order == area.open_order)
    }

    fn selected_area_options(
        &mut self,
        line: usize,
        command: &str,
    ) -> Result<&mut AreaOptions, Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                format!("{command} requires a live work area"),
            ));
        }
        let mut data = self.data.lock();
        let number = data.active;
        let open_order = Self::work_area(&mut data, line, command)?.open_order;
        self.standard.area_options.retain(|number, options| {
            data.areas
                .get(number)
                .is_some_and(|area| area.open_order == options.open_order)
        });
        let options = self.standard.area_options.entry(number).or_default();
        options.open_order = open_order;
        Ok(options)
    }

    pub(super) fn set_area_filter(
        &mut self,
        source: Option<&str>,
        line: usize,
    ) -> Result<(), Error> {
        let filter = source
            .map(|source| {
                syntax::parse_expression(source, &routine_names(self))
                    .map(|expr| (Arc::from(source), Arc::new(expr)))
                    .map_err(|error| Error::new(line, error.message()))
            })
            .transpose()?;
        self.selected_area_options(line, "SET FILTER")?.filter = filter;
        Ok(())
    }

    pub(super) fn set_area_order(
        &mut self,
        name: Option<&str>,
        descending: bool,
        line: usize,
    ) -> Result<(), Error> {
        self.set_order(name, line)?;
        let order = if descending {
            let data = self.data.lock();
            data.areas
                .get(&data.active)
                .and_then(|area| area.order.clone())
        } else {
            None
        };
        self.selected_area_options(line, "SET ORDER")?
            .descending_order = order;
        Ok(())
    }

    pub(super) fn filter_record(
        &mut self,
        number: u16,
        image: &Arc<WorkArea>,
        position: usize,
        expression: &Expr,
        line: usize,
    ) -> Result<bool, Error> {
        let previous = self.scan.replace(ScanRow {
            area: number,
            image: Arc::clone(image),
            position,
        });
        let result = self.eval(expression);
        self.scan = previous;
        truth(&result?, line)
    }

    pub(super) fn navigate_records(
        &mut self,
        navigation: Navigation,
        line: usize,
    ) -> Result<usize, Error> {
        let mut data = self.data.lock();
        let number = data.active;
        let deleted = data.deleted;
        let area = Self::work_area(&mut data, line, navigation.command())?;
        let options = self.area_options(number, area);
        let descending = options.is_some_and(|options| options.descending(area));
        let filter =
            options.and_then(|options| options.filter.as_ref().map(|(_, expr)| Arc::clone(expr)));
        if filter.is_none() && (!descending || matches!(navigation, Navigation::Count))
            || matches!(navigation, Navigation::Skip(0))
        {
            match navigation {
                Navigation::First => area.go_top(deleted),
                Navigation::Last => area.go_bottom(deleted),
                Navigation::Skip(offset) => area.skip(offset, deleted, line)?,
                Navigation::Count => return Ok(area.count(deleted)),
            }
            return Ok(0);
        }
        let image = Arc::new(area.clone());
        drop(data);

        let records = image.table.record_count;
        let index = image.active_index();
        let logical_position = index.map_or(image.position, |index| {
            index.ranks.get(image.position).map_or(records, |rank| {
                if descending {
                    records - 1 - rank
                } else {
                    *rank
                }
            })
        });
        let (start, end, backwards, distance) = match navigation {
            Navigation::First | Navigation::Count => (0, records, false, 1),
            Navigation::Last => (0, records, true, 1),
            Navigation::Skip(offset) if offset > 0 => {
                if image.eof() {
                    return Err(Error::vfp(
                        line,
                        super::END_OF_FILE,
                        "end of file encountered",
                    ));
                }
                (logical_position + 1, records, false, offset as usize)
            }
            Navigation::Skip(offset) => {
                if image.before_first {
                    return Err(Error::vfp(
                        line,
                        super::BEGINNING_OF_FILE,
                        "beginning of file encountered",
                    ));
                }
                (0, logical_position, true, offset.unsigned_abs() as usize)
            }
        };

        let mut select = |start: usize, end: usize, backwards, distance| -> Result<_, Error> {
            let mut found = 0;
            for offset in start..end {
                self.step(line)?;
                let rank = if backwards {
                    end - 1 - (offset - start)
                } else {
                    offset
                };
                let position = index.map_or(rank, |index| {
                    let rank = if descending { records - 1 - rank } else { rank };
                    index.entries[rank].1
                });
                if deleted && image.table.deleted_at(position) {
                    continue;
                }
                if let Some(filter) = &filter
                    && !self.filter_record(number, &image, position, filter, line)?
                {
                    continue;
                }
                found += 1;
                if found == distance {
                    return Ok((Some(position), found));
                }
            }
            Ok((None, found))
        };
        let (position, count) = select(
            start,
            end,
            backwards,
            if matches!(navigation, Navigation::Count) {
                usize::MAX
            } else {
                distance
            },
        )?;
        let before_first = records == 0 || position.is_none() && backwards;
        let position =
            if position.is_none() && matches!(navigation, Navigation::Skip(offset) if offset < 0) {
                select(0, records, false, 1)?.0
            } else {
                position
            };
        let mut data = self.data.lock();
        let area = data
            .areas
            .get_mut(&number)
            .filter(|area| {
                area.open_order == image.open_order
                    && Arc::ptr_eq(&area.table, &image.table)
                    && Arc::ptr_eq(&area.indexes, &image.indexes)
                    && area.position == image.position
                    && area.before_first == image.before_first
                    && area.order == image.order
            })
            .ok_or_else(|| Error::new(line, "work area changed during record navigation"))?;
        area.position = position.unwrap_or(records);
        area.before_first = before_first;
        Ok(count)
    }

    pub(super) fn data_path(
        &mut self,
        name: &str,
        extension: &str,
        create: bool,
        line: usize,
    ) -> Result<Option<PathBuf>, Error> {
        let result = if let Some(host) = self.host.as_deref_mut() {
            host.data_path(name, extension, &self.program.name, create)
        } else if let Some(files) = &self.files {
            files.data_path(name, extension, create).map(Some)
        } else {
            Ok(None)
        };
        result.map_err(|message| Error::new(line, message))
    }

    pub(super) fn table_path(&mut self, name: &str, line: usize) -> Result<TablePath, Error> {
        if let Some((database, file)) = self.database_table(name, line)? {
            return Ok(TablePath {
                database: Some(database),
                file: Some(file),
            });
        }
        let file = match self.data_path(name, "dbf", false, line) {
            Ok(file) => file,
            Err(error) => {
                let pending = self
                    .data_path(name, "dbf", true, line)
                    .ok()
                    .flatten()
                    .filter(|path| self.data.lock().pending_disk(path).is_some());
                match pending {
                    Some(path) => Some(path),
                    None => return Err(error),
                }
            }
        };
        Ok(TablePath {
            database: None,
            file,
        })
    }

    pub(super) fn create_cursor(&mut self, source: &str, line: usize) -> Result<(), Error> {
        let fail = |error: xml_cursor::CursorError| Error::new(line, error.to_string());
        let mut spec =
            xml_cursor::parse_create_cursor_with_nulls(source, self.standard.settings.null)
                .map_err(fail)?;
        for column in &mut spec.columns {
            if column.data_type == CursorType::Float {
                column.data_type = CursorType::Numeric;
            }
        }
        let cursor = if let Some(name) = spec.from_array.as_deref() {
            let array = self.array(&name.to_ascii_uppercase(), line)?;
            let length = |attribute| {
                super::stdlib::arrays::alen(&array, Some(attribute))
                    .map_err(|error| super::standard_functions::array_error(line, error))
            };
            let rows = length(1)?;
            let columns = length(2)?.max(1);
            if rows > 255 || columns > 18 {
                return Err(Error::new(line, "cursor field array exceeds schema limits"));
            }
            let mut fields = Vec::with_capacity(rows);
            for row in 1..=rows {
                let mut field = Vec::with_capacity(columns);
                for column in 1..=columns {
                    let value = array
                        .get_1d((row - 1) * columns + column)
                        .map_err(|error| Error::new(line, error.to_string()))?;
                    field.push(
                        value_to_cell(from_array_value(value), CursorType::Character)
                            .map_err(|message| Error::new(line, message))?,
                    );
                }
                fields.push(field);
            }
            spec.build_from_array(&fields).map_err(fail)?
        } else {
            spec.build(None).map_err(fail)?
        };
        self.install_cursor(cursor.alias(), cursor.columns(), &[], line)
    }

    fn install_cursor(
        &mut self,
        alias: &str,
        columns: &[CursorColumn],
        rows: &[Vec<CursorCell>],
        line: usize,
    ) -> Result<(), Error> {
        self.require_cursor_command(line)?;
        let fail = |error: String| Error::new(line, error);
        let fields = columns
            .iter()
            .map(|column| {
                let kind = match column.data_type {
                    CursorType::Character | CursorType::Varchar | CursorType::Null => b'C',
                    CursorType::Numeric => b'N',
                    CursorType::Integer => b'I',
                    CursorType::Float => b'F',
                    CursorType::Double => b'B',
                    CursorType::Currency => b'Y',
                    CursorType::Logical => b'L',
                    CursorType::Date => b'D',
                    CursorType::DateTime => b'T',
                    CursorType::Memo => b'M',
                };
                Ok((
                    column.name.as_str(),
                    kind,
                    u8::try_from(column.width.max(1))
                        .map_err(|_| Error::new(line, "cursor field width exceeded"))?,
                    column.scale,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let nulls = columns
            .iter()
            .map(|column| column.nullable)
            .collect::<Vec<_>>();
        let (bytes, memo) = dbf::create_with_nullable(&fields, &nulls).map_err(fail)?;
        // A writable snapshot with no path stays in the data session.
        let mut snapshot = DiskTable {
            path: PathBuf::new(),
            bytes: bytes.into(),
            memo: memo.map(Arc::from),
            memo_path: PathBuf::new(),
            writable: true,
        };
        if !rows.is_empty() {
            let mut editor = dbf::Editor::new(snapshot.bytes.to_vec()).map_err(fail)?;
            let mut memo = None;
            for values in rows {
                self.step(line)?;
                let row = editor.append_blank().map_err(fail)?;
                for (column, cell) in columns.iter().zip(values) {
                    let value = cell_to_value(cell.clone()).map_err(fail)?;
                    write_value(&mut editor, row, &column.name, value, &snapshot, &mut memo)
                        .map_err(fail)?;
                }
            }
            snapshot.bytes = editor.finish().into();
            if let Some(memo) = memo {
                snapshot.memo = Some(memo.into());
            }
        }
        let table = Table::parse(&snapshot.bytes)
            .map_err(|error| Error::new(line, error.to_string()))?
            .into_owned();
        let mut data = self.data.lock();
        let number = data.free_number();
        data.insert(number, Some(alias.to_ascii_uppercase()), table, None)
            .map_err(fail)?;
        data.areas
            .get_mut(&number)
            .expect("new cursor is open")
            .disk = Some(snapshot);
        data.active = number;
        Ok(())
    }

    fn require_cursor_command(&self, line: usize) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot create or write to a cursor",
            ));
        }
        Ok(())
    }

    pub(super) fn xml_function(
        &mut self,
        name: &str,
        values: &[Value],
        line: usize,
    ) -> Result<Value, Error> {
        let args = Args { values, line };
        if name == "CURSORTOXML" {
            self.export_xml(args)
        } else {
            self.import_xml(args)
        }
    }

    fn export_xml(&mut self, args: Args<'_>) -> Result<Value, Error> {
        let line = args.line;
        let (area, deleted) = {
            let data = self.data.lock();
            let number = if matches!(args.values.first(), Some(Value::Number(0.0))) {
                Some(data.active)
            } else {
                args.area(&data)?
            };
            let area = number
                .and_then(|number| data.areas.get(&number))
                .ok_or_else(|| {
                    Error::vfp(
                        line,
                        super::ALIAS_NOT_FOUND,
                        "XML source work area is not open",
                    )
                })?;
            (area.clone(), data.deleted)
        };
        let destination = args.text(1)?;
        let format = args.optional(2)?.unwrap_or(1);
        let flags = args.optional::<u32>(3)?.unwrap_or_default();
        let count = args
            .optional::<usize>(4)?
            .filter(|&count| count > 0)
            .unwrap_or(usize::MAX);
        let schema = args.values.get(5).map(|_| args.text(5)).transpose()?;
        let location = args.values.get(6).map(|_| args.text(6)).transpose()?;
        let namespace = args.values.get(7).map(|_| args.text(7)).transpose()?;
        if namespace.is_some_and(|name| !name.is_empty()) {
            return Err(Error::new(line, "XML target namespaces are unsupported"));
        }
        let columns = xml_columns(&area, line)?;
        let mut rows = Vec::new();
        for (position, record) in area.table.records().enumerate() {
            if rows.len() == count {
                break;
            }
            self.step(line)?;
            if deleted && record.deleted {
                continue;
            }
            if (rows.len() + 1) * columns.len() > 1_000_000 {
                return Err(Error::new(line, "XML cursor cell limit exceeded"));
            }
            let row = area
                .table
                .fields
                .iter()
                .zip(&columns)
                .map(|(field, column)| {
                    if column.data_type == CursorType::Currency
                        && let dbf::Value::Currency(value) = record
                            .value(field)
                            .map_err(|error| Error::new(line, error.to_string()))?
                    {
                        return Ok(CursorCell::Currency(value));
                    }
                    let value = field_value(&area, position, field, line)?;
                    value_to_cell(value, column.data_type).map_err(|error| Error::new(line, error))
                })
                .collect::<Result<Vec<_>, _>>()?;
            rows.push(row);
        }
        // Invert flag 1 to match the VFP option for compact XML.
        let (row_name, output_format, output_flags) = if format == 3 {
            ("row", 2, flags & !xml_cursor::XML_INDENT)
        } else {
            (
                area.alias.as_deref().unwrap_or("cursor"),
                format,
                flags ^ xml_cursor::XML_INDENT,
            )
        };
        let xml = xml_cursor::cursor_to_xml(
            row_name,
            &columns,
            &rows,
            XmlOptions {
                output_format,
                flags: output_flags,
                schema_location: if schema == Some("1") {
                    schema
                } else {
                    location.or(schema)
                },
            },
        )
        .map_err(|error| Error::new(line, error.to_string()))?;
        self.string_work(xml.len(), line)?;
        let bytes = if flags & 32 != 0 {
            xml.as_bytes().to_vec()
        } else {
            encode_windows_1252(&xml)
                .ok_or_else(|| Error::new(line, "XML text requires Windows-1252 or UTF-8 output"))?
        };
        if flags & 512 != 0 {
            let root = self.file_workspace(line)?;
            filesys::strtofile(&root, &bytes, destination, filesys::WriteMode::Overwrite)
                .map_err(|error| Error::new(line, error.to_string()))?;
        } else {
            let target = super::syntax::parse_target(destination, &routine_names(self))
                .map_err(|error| Error::new(line, error.message()))?;
            self.store_target(&target, character(xml), line)?;
        }
        Ok(Value::Number(bytes.len() as f64))
    }

    fn import_xml(&mut self, args: Args<'_>) -> Result<Value, Error> {
        let line = args.line;
        self.require_cursor_command(line)?;
        let flags = args.optional::<u32>(2)?.unwrap_or_default();
        let input = args.text(0)?;
        let xml = if flags & 512 != 0 {
            let root = self.file_workspace(line)?;
            let bytes = filesys::filetostr(&root, input)
                .map_err(|error| Error::new(line, error.to_string()))?;
            if bytes.len() > xml_cursor::MAX_XML_BYTES {
                return Err(Error::new(line, "XML input size limit exceeded"));
            }
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
            std::str::from_utf8(bytes).map_or_else(|_| decode_windows_1252(bytes), str::to_owned)
        } else {
            if input.len() > xml_cursor::MAX_XML_BYTES {
                return Err(Error::new(line, "XML input size limit exceeded"));
            }
            input.to_owned()
        };
        let alias = args
            .values
            .get(1)
            .map(|_| args.text(1))
            .transpose()?
            .unwrap_or_default();
        let append = if flags & 8192 != 0 {
            let data = self.data.lock();
            let number = if alias.is_empty() {
                Some(data.active)
            } else {
                data.alias_number(alias)
            };
            let (number, area) = number
                .and_then(|number| data.areas.get(&number).map(|area| (number, area)))
                .ok_or_else(|| {
                    Error::vfp(
                        line,
                        super::ALIAS_NOT_FOUND,
                        "XML destination work area is not open",
                    )
                })?;
            Some((number, xml_columns(area, line)?))
        } else {
            None
        };
        let CursorData { columns, rows } =
            xml_cursor::xml_to_cursor(&xml, append.as_ref().map(|(_, columns)| columns.as_slice()))
                .map_err(|error| Error::new(line, error.to_string()))?;
        let count = rows.len();
        if let Some((number, _)) = append {
            let rows = rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .enumerate()
                        .map(|(index, cell)| cell_to_value(cell).map(|value| (index, value)))
                        .collect::<Result<Vec<_>, _>>()
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| Error::new(line, error))?;
            self.edit_area(number, Edit::AppendRows(rows), line)?;
        } else {
            self.install_cursor(
                if alias.is_empty() { "XMLRESULT" } else { alias },
                &columns,
                &rows,
                line,
            )?;
        }
        self.store("_TALLY", Value::Number(count as f64));
        Ok(Value::Number(count as f64))
    }

    pub(super) fn create_table(
        &mut self,
        path: &Expr,
        fields: &[FieldDefinition],
        line: usize,
    ) -> Result<(), Error> {
        let Value::Character(path) = self.eval(path)? else {
            return Err(Error::new(line, "table name must be character data"));
        };
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot create a table",
            ));
        }
        let number = self.data.lock().active;
        self.flush_row(number, line)?;
        let file = self
            .data_path(&path, "dbf", true, line)?
            .ok_or_else(|| Error::new(line, "CREATE TABLE requires a scoped data directory"))?;
        let alias = file_alias(&path);
        let fields = fields
            .iter()
            .map(|field| (field.name.as_str(), field.kind, field.width, field.decimals))
            .collect::<Vec<_>>();
        let (bytes, memo) = dbf::create(&fields).map_err(|message| Error::new(line, message))?;
        let table = Table::parse(&bytes)
            .map_err(|err| Error::new(line, err.to_string()))?
            .into_owned();
        let mut data = self.data.lock();
        if data
            .areas
            .get(&number)
            .is_some_and(|area| area.buffered.is_some())
        {
            return Err(Error::new(line, "work area has pending buffered edits"));
        }
        data.validate_insert(number, Some(&alias), &table, 0)
            .map_err(|message| Error::new(line, message))?;
        let disk = data
            .create_disk(file, bytes, memo)
            .map_err(|message| Error::new(line, message))?;
        let display = if PathBuf::from(path.as_ref()).extension().is_some() {
            path.to_string()
        } else {
            format!("{path}.dbf")
        };
        data.insert(number, Some(alias), table, Some(display))
            .map_err(|message| Error::new(line, message))?;
        let database = data
            .current_database()
            .map(|database| database.path.clone());
        let area = data.areas.get_mut(&number).expect("table was inserted");
        area.disk = Some(disk);
        area.database = database;
        Ok(())
    }

    pub(super) fn edit_table(&mut self, edit: Edit<'_>, line: usize) -> Result<(), Error> {
        let number = self.data.lock().active;
        self.edit_area(number, edit, line).map(drop)
    }

    pub(super) fn edit_area(
        &mut self,
        number: u16,
        edit: Edit<'_>,
        line: usize,
    ) -> Result<usize, Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot write to a table",
            ));
        }
        let fail = |message: String| Error::new(line, message);
        let browse = match &edit {
            Edit::Browse(alias, action) => Some((*alias, *action)),
            _ => None,
        };
        if matches!(
            edit,
            Edit::Append | Edit::Insert(..) | Edit::AppendRows(_) | Edit::Zap(_)
        ) {
            self.flush_row(number, line)?;
        }
        let (snapshot, image, hide_deleted) = {
            let data = self.data.lock();
            let hide_deleted = data.deleted;
            let area = data.areas.get(&number).ok_or_else(|| {
                Error::vfp(
                    line,
                    super::NO_OPEN_TABLE,
                    "table editing requires an open work area",
                )
            })?;
            if let Some((alias, _)) = browse {
                if data.alias_number(alias) != Some(number) {
                    return Err(Error::new(line, format!("unknown table alias {alias}")));
                }
                if !browse_writable(area, data.transaction_level()) {
                    return Err(Error::new(
                        line,
                        "work area does not allow immediate editing",
                    ));
                }
            }
            if area.buffering > 1 && matches!(edit, Edit::Pack | Edit::AddColumn(_) | Edit::Zap(_))
            {
                return Err(Error::new(
                    line,
                    "structure changes require an unbuffered table",
                ));
            }
            let snapshot = area
                .disk
                .clone()
                .filter(|disk| disk.writable)
                .ok_or_else(|| {
                    Error::new(
                        line,
                        "editing requires a writable DBF in a scoped data directory",
                    )
                })?;
            (snapshot, Arc::new(area.clone()), hide_deleted)
        };
        if image.table.table_flags & 1 != 0 && image.indexes.iter().all(|index| !index.compound) {
            return Err(Error::new(
                line,
                "editing requires the structural CDX to be open",
            ));
        }
        let count = image.table.record_count;
        let position = image.position;
        let mut editor = dbf::Editor::new(snapshot.bytes.to_vec()).map_err(fail)?;
        let mut memo = None;
        let mut next = position;
        let mut affected = 0;
        let mut changes = Changes::new();
        let field_number = |name: &str| {
            image
                .table
                .fields
                .iter()
                .position(|field| field.name.eq_ignore_ascii_case(name))
                .map(|index| index + 1)
                .expect("edited field is present")
        };
        let packed = matches!(edit, Edit::Pack | Edit::Zap(_));
        let conditional = matches!(edit, Edit::Mark(..) | Edit::Replace(..));
        match edit {
            Edit::Browse(_, action) => match action {
                BrowseEdit::Cell(recno, name, raw) => {
                    let row = browse_record(recno, count, line)?;
                    write_browse_cell(&mut editor, row, name, raw, &snapshot, &mut memo)
                        .map_err(fail)?;
                }
                BrowseEdit::Append => {
                    next = editor.append_blank().map_err(fail)?;
                    affected = next + 1;
                }
                BrowseEdit::ToggleDelete(recno) => {
                    let row = browse_record(recno, count, line)?;
                    let deleted = !image.table.deleted_at(row);
                    editor.mark(row, deleted).map_err(fail)?;
                    affected = usize::from(deleted);
                }
            },
            Edit::Gather(fields) => {
                if position >= count {
                    return Err(Error::vfp(
                        line,
                        super::END_OF_FILE,
                        "GATHER requires a current record",
                    ));
                }
                if fields.is_empty() {
                    return Ok(0);
                }
                for (name, value) in fields {
                    write_value(&mut editor, position, &name, value, &snapshot, &mut memo)
                        .map_err(fail)?;
                    if image.buffering > 1 {
                        changes
                            .entry(position)
                            .or_default()
                            .insert(field_number(&name));
                    }
                }
                affected = 1;
            }
            Edit::AppendRows(rows) => {
                if rows.is_empty() {
                    return Ok(0);
                }
                for values in rows {
                    self.step(line)?;
                    next = editor.append_blank().map_err(fail)?;
                    for (index, value) in values {
                        let field = &image.table.fields[index];
                        write_value(&mut editor, next, &field.name, value, &snapshot, &mut memo)
                            .map_err(fail)?;
                    }
                    if image.buffering > 1 {
                        changes.insert(next, (1..=image.table.fields.len()).collect());
                    }
                    affected += 1;
                }
            }
            Edit::Zap(spec) => {
                let output = spec
                    .execute(
                        &snapshot.bytes,
                        self.standard.settings.exclusive,
                        &self.standard.settings,
                        |_| Ok(true),
                    )
                    .map_err(fail)?;
                let Some(output) = output else { return Ok(0) };
                editor = dbf::Editor::new(output.data).map_err(fail)?;
                memo = output.memo;
                next = 0;
                affected = count;
            }
            Edit::Append => {
                next = editor.append_blank().map_err(fail)?;
                if image.buffering > 1 {
                    changes.entry(next).or_default();
                }
                affected = 1;
            }
            Edit::Insert(names, values) => {
                if names.len() != values.len()
                    || names.iter().collect::<HashSet<_>>().len() != names.len()
                {
                    return Err(Error::new(
                        line,
                        "INSERT requires one value per distinct column",
                    ));
                }
                next = editor.append_blank().map_err(fail)?;
                for (name, expression) in names.iter().zip(values) {
                    let value = self.eval(expression)?;
                    write_value(&mut editor, next, name, value, &snapshot, &mut memo)
                        .map_err(fail)?;
                }
                if image.buffering > 1 {
                    changes.insert(next, names.iter().map(|name| field_number(name)).collect());
                }
                affected = 1;
            }
            Edit::AddColumn(field) => {
                let mut columns = image
                    .table
                    .fields
                    .iter()
                    .map(dbf::ColumnSpec::from)
                    .collect::<Vec<_>>();
                columns.push(dbf::ColumnSpec {
                    name: field.name.clone(),
                    kind: field.kind,
                    width: field.width,
                    decimals: field.decimals,
                    nullable: false,
                });
                let (bytes, new_memo) = dbf::migrate(&snapshot.bytes, &columns).map_err(fail)?;
                editor = dbf::Editor::new(bytes).map_err(fail)?;
                if snapshot.memo.is_none() {
                    memo = new_memo;
                }
            }
            Edit::Pack => editor.pack(),
            Edit::Mark(_, _) | Edit::Replace(_, _) => {
                let (condition, recall) = match edit {
                    Edit::Replace(_, condition) => (condition, false),
                    Edit::Mark(deleted, condition) => (condition, !deleted),
                    _ => unreachable!(),
                };
                let rows = if condition.is_some() {
                    0..count
                } else {
                    position..(position + 1).min(count)
                };
                for row in rows {
                    self.step(line)?;
                    if condition.is_some() && hide_deleted && !recall && image.table.deleted_at(row)
                    {
                        continue;
                    }
                    let previous = self.scan.replace(ScanRow {
                        area: number,
                        position: row,
                        image: Arc::clone(&image),
                    });
                    let result = (|| {
                        if let Some(condition) = condition
                            && !truth(&self.eval(condition)?, line)?
                        {
                            return Ok(());
                        }
                        affected += 1;
                        match edit {
                            Edit::Replace(fields, _) => {
                                for (name, expr) in fields {
                                    let value = self.eval(expr)?;
                                    write_value(
                                        &mut editor,
                                        row,
                                        name,
                                        value,
                                        &snapshot,
                                        &mut memo,
                                    )
                                    .map_err(fail)?;
                                    if image.buffering > 1 {
                                        changes.entry(row).or_default().insert(field_number(name));
                                    }
                                }
                            }
                            Edit::Mark(deleted, _) => {
                                editor.mark(row, deleted).map_err(fail)?;
                                if image.buffering > 1 {
                                    changes.entry(row).or_default().insert(0);
                                }
                            }
                            _ => unreachable!(),
                        }
                        Ok::<_, Error>(())
                    })();
                    self.scan = previous;
                    result?;
                }
            }
        }
        if affected == 0 && conditional {
            return Ok(0);
        }
        let bytes = editor.finish();
        let memo = memo.map(Arc::from).or_else(|| snapshot.memo.clone());
        let mut indexes = Arc::clone(&image.indexes);
        if !indexes.is_empty() {
            let mut updated = super::WorkArea::new(
                image.alias.clone(),
                Table::parse(&bytes)
                    .map_err(|error| Error::new(line, error.to_string()))?
                    .into_owned(),
                hide_deleted,
            );
            updated.disk = Some(DiskTable {
                memo: memo.clone(),
                ..snapshot.clone()
            });
            indexes = self
                .rebuild_indexes(number, Arc::new(updated), &indexes, line)?
                .into();
        }
        let mut data = self.data.lock();
        if data
            .areas
            .get(&number)
            .is_none_or(|area| !Arc::ptr_eq(&area.indexes, &image.indexes))
        {
            return Err(Error::new(line, "indexes changed during editing"));
        }
        if let Some((_, action)) = browse {
            let area = &data.areas[&number];
            if !browse_writable(area, data.transaction_level()) {
                return Err(Error::new(
                    line,
                    "work area no longer allows immediate editing",
                ));
            }
            if !matches!(action, BrowseEdit::Append) {
                next = area.position;
            }
        }
        if snapshot.path.as_os_str().is_empty() {
            let table = Table::parse(&bytes)
                .map_err(|error| Error::new(line, error.to_string()))?
                .into_owned();
            let alias = image.alias.as_deref();
            data.validate_insert(number, alias, &table, 0)
                .map_err(fail)?;
            let area = data.areas.get_mut(&number).expect("cursor remained open");
            if !area
                .disk
                .as_ref()
                .is_some_and(|disk| Arc::ptr_eq(&disk.bytes, &snapshot.bytes))
            {
                return Err(Error::new(line, "cursor changed during editing"));
            }
            area.replace_image(
                DiskTable {
                    bytes: bytes.into(),
                    memo,
                    ..snapshot
                },
                Arc::new(table),
                indexes,
                next,
            );
            return Ok(affected);
        }
        drop(image);
        data.update_disk(
            number,
            &snapshot,
            TableUpdate {
                bytes,
                memo,
                position: next,
                packed,
                indexes,
                changes,
                immediate: browse.is_some(),
            },
        )
        .map_err(fail)?;
        Ok(affected)
    }

    pub(super) fn mutate_sql(
        &mut self,
        target: &str,
        mutation: &Mutation,
        line: usize,
    ) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot write to a table",
            ));
        }
        let alias = file_alias(target.rsplit('!').next().unwrap_or(target));
        let bare = !target.contains(['.', '/', '\\', '!']);
        let mut open = bare
            .then(|| self.data.lock().alias_number(&alias))
            .flatten();
        if open.is_none()
            && let Some(file) = self.table_path(target, line)?.file
        {
            open = self.data.lock().table_number(&file);
        }
        let number = if let Some(number) = open {
            number
        } else {
            let path = Expr {
                line,
                kind: ExprKind::Literal(Value::Character(target.into())),
            };
            self.use_table(
                Some(&path),
                Some(&super::syntax::AreaSelector::Number(0)),
                None,
                &super::syntax::UseOptions::default(),
                line,
            )?;
            self.data
                .lock()
                .alias_number(&alias)
                .ok_or_else(|| Error::new(line, "SQL table did not open"))?
        };
        let all = Expr {
            line,
            kind: ExprKind::Literal(Value::Logical(true)),
        };
        let result = match mutation {
            Mutation::Insert(names, args) if names.is_empty() => {
                let names = self.data.lock().areas[&number]
                    .table
                    .fields
                    .iter()
                    .map(|field| field.name.to_ascii_uppercase())
                    .collect::<Vec<_>>();
                self.edit_area(number, Edit::Insert(&names, args), line)
            }
            Mutation::Insert(names, args) => {
                self.edit_area(number, Edit::Insert(names, args), line)
            }
            Mutation::Update(fields, condition) => self.edit_area(
                number,
                Edit::Replace(fields, Some(condition.as_ref().unwrap_or(&all))),
                line,
            ),
            Mutation::Delete(condition) => self.edit_area(
                number,
                Edit::Mark(true, Some(condition.as_ref().unwrap_or(&all))),
                line,
            ),
            Mutation::AddColumn(field) => self.edit_area(number, Edit::AddColumn(field), line),
        };
        if open.is_none() {
            let mut data = self.data.lock();
            data.areas.remove(&number);
        }
        let count = result?;
        self.store("_TALLY", Value::Number(count as f64));
        Ok(())
    }

    pub(super) fn select_sql(&mut self, source: &str, line: usize) -> Result<(), Error> {
        let sql_error = |error: sql::SqlError| Error::new(line, error.to_string());
        let (query, array_target) =
            syntax::parse_sql_command(source).map_err(|message| Error::new(line, message))?;
        let mut catalog = sql::Catalog::default();
        for (database, name) in query.table_sources() {
            if database.is_none()
                && let Some(table) = self.data.table(name)
            {
                catalog.insert_table(None, name, table).map_err(sql_error)?;
                continue;
            }
            let qualified =
                database.map_or_else(|| name.to_owned(), |database| format!("{database}!{name}"));
            let path = self.table_path(&qualified, line)?.file;
            let open = path.as_ref().and_then(|path| {
                let data = self.data.lock();
                data.table_number(path)
                    .map(|number| Arc::clone(&data.areas[&number].table))
            });
            if let Some(table) = open {
                catalog
                    .insert_table(database, name, table)
                    .map_err(sql_error)?;
                continue;
            }
            let bytes = if let Some(path) = path {
                let pending = self.data.lock().pending_disk(&path);
                pending.map_or_else(|| read(&path), |disk| Ok(disk.bytes.to_vec()))
            } else {
                self.host
                    .as_deref_mut()
                    .ok_or_else(|| Error::new(line, format!("unknown table {name}")))?
                    .read_table_from(name, &self.program.name)
            }
            .map_err(|message| Error::new(line, message))?;
            catalog
                .insert_dbf(database, name, &bytes)
                .map_err(sql_error)?;
        }
        let relation = query
            .execute_with_variables(&catalog, &self.data, &|name| {
                let value = self.variable(name)?.value.borrow().clone();
                array_value(value, line).ok()
            })
            .map_err(sql_error)?;
        let count = relation.rows.len();
        match &query.options().destination {
            Some(sql::Destination::Cursor(alias)) => {
                materialize(&self.data, alias, relation)
                    .map_err(|message| Error::new(line, message))?;
            }
            Some(sql::Destination::Array(name)) => {
                if let Some(array) = relation.to_array().map_err(sql_error)? {
                    if let Some(target) = &array_target {
                        let operand = self.array_operand(target, line)?;
                        self.store_array_operand(operand, Arc::new(array), line)?;
                    } else {
                        self.store(&name.to_ascii_uppercase(), Value::Array(Arc::new(array)));
                    }
                }
            }
            _ => return Err(Error::new(line, "expected INTO CURSOR or INTO ARRAY")),
        }
        self.store("_TALLY", Value::Number(count as f64));
        Ok(())
    }
}

fn xml_columns(area: &super::WorkArea, line: usize) -> Result<Vec<CursorColumn>, Error> {
    area.table
        .fields
        .iter()
        .map(|field| {
            let kind = match field.kind {
                b'C' => CursorType::Character,
                b'N' | b'F' if field.width > 20 => CursorType::Double,
                b'N' => CursorType::Numeric,
                b'F' => CursorType::Float,
                b'I' => CursorType::Integer,
                b'B' => CursorType::Double,
                b'Y' => CursorType::Currency,
                b'L' => CursorType::Logical,
                b'D' => CursorType::Date,
                b'T' => CursorType::DateTime,
                b'M' if field.flags() & 4 == 0 => CursorType::Memo,
                _ => {
                    return Err(Error::new(
                        line,
                        format!("unsupported XML field type for {}", field.name),
                    ));
                }
            };
            let mut column = CursorColumn::new(&field.name, kind);
            if kind != CursorType::Double || field.kind == b'B' {
                column.width = field.width;
                column.scale = field.decimals;
            }
            column.nullable = field.nullable();
            column.no_cp_trans = matches!(field.kind, b'C' | b'M') && field.flags() & 4 != 0;
            Ok(column)
        })
        .collect()
}

fn value_to_cell(value: Value, kind: CursorType) -> Result<CursorCell, String> {
    Ok(match value {
        Value::Null => CursorCell::Null,
        Value::Logical(value) => CursorCell::Logical(value),
        Value::Number(value) => match kind {
            CursorType::Integer => CursorCell::Integer(value as i32),
            CursorType::Float => CursorCell::Float(value),
            CursorType::Double => CursorCell::Double(value),
            _ => CursorCell::Numeric(value),
        },
        Value::Currency(value) => CursorCell::Currency(value),
        Value::Character(value) => match kind {
            CursorType::Memo => CursorCell::Memo(value.to_string()),
            CursorType::Varchar => CursorCell::Varchar(value.to_string()),
            _ => CursorCell::Character(value.to_string()),
        },
        Value::Date(value) => {
            CursorCell::Date(VfpDate::from_prg_bytes(value).ok_or("invalid cursor date")?)
        }
        Value::DateTime(value) => CursorCell::DateTime(value),
        _ => return Err("unsupported cursor value".into()),
    })
}

fn cell_to_value(cell: CursorCell) -> Result<Value, String> {
    Ok(match cell {
        CursorCell::Null => Value::Null,
        CursorCell::Logical(value) => Value::Logical(value),
        CursorCell::Numeric(value) | CursorCell::Float(value) | CursorCell::Double(value) => {
            Value::Number(value)
        }
        CursorCell::Integer(value) => Value::Number(f64::from(value)),
        CursorCell::Currency(value) => Value::Currency(value),
        CursorCell::Character(value) | CursorCell::Varchar(value) | CursorCell::Memo(value) => {
            character(value)
        }
        CursorCell::Date(value) => Value::Date(value.to_prg_bytes().ok_or("invalid cursor date")?),
        CursorCell::DateTime(value) => Value::DateTime(value),
    })
}

pub(super) fn write_value(
    editor: &mut dbf::Editor,
    row: usize,
    name: &str,
    value: Value,
    snapshot: &DiskTable,
    memo: &mut Option<Vec<u8>>,
) -> Result<(), String> {
    let field = editor.field(name)?;
    match (field.kind, value) {
        (_, Value::Null) => editor.set_null(row, name),
        (b'C', Value::Character(text)) => {
            let mut bytes = encode_field_text(snapshot, &text)?;
            bytes.truncate(field.width);
            editor.set(row, name, &bytes, false)
        }
        (b'N' | b'F', Value::Number(number)) => {
            let value = format!("{number:.precision$}", precision = field.decimals as usize);
            editor.set(row, name, value.as_bytes(), true)
        }
        (b'B', Value::Number(value)) => editor.set(row, name, &value.to_le_bytes(), false),
        (b'I', Value::Number(value))
            if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value.round()) =>
        {
            editor.set(row, name, &(value.round() as i32).to_le_bytes(), false)
        }
        (b'Y', Value::Currency(value)) => editor.set(row, name, &value.to_le_bytes(), false),
        (b'T', Value::DateTime(value)) => {
            let mut bytes = [0; 8];
            let day = value.date.to_julian_day().ok_or("invalid DateTime date")?;
            bytes[..4].copy_from_slice(&day.to_le_bytes());
            bytes[4..].copy_from_slice(&(value.seconds * 1000).to_le_bytes());
            editor.set(row, name, &bytes, false)
        }
        (b'Y', Value::Number(value))
            if (i64::MIN as f64..i64::MAX as f64).contains(&(value * 10_000.0).round()) =>
        {
            editor.set(
                row,
                name,
                &((value * 10_000.0).round() as i64).to_le_bytes(),
                false,
            )
        }
        (b'L', Value::Logical(value)) => {
            editor.set(row, name, if value { b"T" } else { b"F" }, false)
        }
        (b'D', Value::Date(value)) => editor.set(row, name, &value, false),
        (b'M', Value::Character(text)) if field.flags() & 4 == 0 => {
            let pointer = if text.is_empty() {
                [0; 4]
            } else {
                let prior = snapshot.memo.as_deref().ok_or("missing FPT memo file")?;
                let memo = memo.get_or_insert_with(|| prior.to_vec());
                let bytes = encode_field_text(snapshot, &text)?;
                if bytes.len() > 1024 * 1024 {
                    return Err("memo text limit exceeded".into());
                }
                dbf::append_memo(memo, &bytes)?
            };
            editor.set(row, name, &pointer, false)
        }
        _ => Err(format!("replacement has an incompatible type for {name}")),
    }
}

pub(super) fn encode_field_text(snapshot: &DiskTable, text: &str) -> Result<Vec<u8>, String> {
    let mark = snapshot.bytes[29];
    match (mark, Table::parse_code_page(mark)) {
        (0 | 3, _) => encode_windows_1252(text).ok_or("text requires Windows-1252".to_owned()),
        (_, Some(page)) => crate::text::CodePage::try_from(page)
            .and_then(|page| page.encode(text))
            .map_err(|err| err.to_string()),
        _ => Err("unsupported DBF code page".into()),
    }
}

fn browse_record(recno: usize, count: usize, line: usize) -> Result<usize, Error> {
    recno
        .checked_sub(1)
        .filter(|row| *row < count)
        .ok_or_else(|| Error::vfp(line, super::RECORD_OUT_OF_RANGE, "record is out of range"))
}

fn materialize(data: &DataSession, alias: &str, relation: sql::Relation) -> Result<(), String> {
    let names = (0..relation.columns.len())
        .map(|index| format!("COL{}", index + 1))
        .collect::<Vec<_>>();
    let columns = relation
        .columns
        .iter()
        .zip(&names)
        .map(|(column, name)| {
            let (kind, width, scale) = match column.kind {
                b'I' | b'N' | b'F' => (b'N', 42, 4),
                kind => (
                    kind,
                    u8::try_from(column.width).map_err(|_| "cursor field width exceeded")?,
                    0,
                ),
            };
            Ok((name.as_str(), kind, width, scale))
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let nulls = relation
        .columns
        .iter()
        .map(|column| column.nullable)
        .collect::<Vec<_>>();
    let (bytes, _) = dbf::create_with_nullable(&columns, &nulls)?;
    let mut editor = dbf::Editor::new(bytes)?;
    for values in relation.rows {
        let row = editor.append_blank()?;
        for ((name, kind, _, _), value) in columns.iter().copied().zip(values) {
            match value {
                sql::Value::Null => editor.set_null(row, name)?,
                sql::Value::Text(bytes) if kind == b'T' => {
                    editor.set(row, name, &sql::datetime_to_dbf(&bytes)?, false)?
                }
                sql::Value::Text(bytes) => editor.set(row, name, &bytes, false)?,
                sql::Value::Logical(flag) => {
                    editor.set(row, name, if flag { b"T" } else { b"F" }, false)?
                }
                sql::Value::Date(date) => editor.set(row, name, &date, false)?,
                sql::Value::Currency(amount) => {
                    editor.set(row, name, &amount.to_le_bytes(), false)?
                }
                sql::Value::Number(amount) => {
                    let magnitude = amount.unsigned_abs();
                    let sign = if amount < 0 { "-" } else { "" };
                    let rendered =
                        format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000);
                    editor.set(row, name, rendered.as_bytes(), true)?;
                }
            }
        }
    }
    let bytes = editor.finish();
    let mut table = Table::parse(&bytes).map_err(|err| err.to_string())?;
    for (field, column) in table.fields.iter_mut().zip(relation.columns) {
        field.name = column.name;
    }
    let mut state = data.lock();
    let number = state
        .alias_number(alias)
        .unwrap_or_else(|| state.free_number());
    if state
        .areas
        .get(&number)
        .is_some_and(|area| area.path.is_some())
    {
        return Err(format!("cursor alias {alias} is already used by a table"));
    }
    state.insert(number, Some(alias.to_owned()), table, None)?;
    state.active = number;
    Ok(())
}

pub(super) fn field_value(
    area: &super::WorkArea,
    position: usize,
    field: &dbf::Field,
    line: usize,
) -> Result<Value, Error> {
    let Some(record) = area.table.record(position) else {
        return Ok(Value::Null);
    };
    let fail = |message: &str| Error::new(line, message);
    let value = record
        .value(field)
        .map_err(|error| Error::new(line, error.to_string()))?;
    Ok(match value {
        dbf::Value::Null | dbf::Value::Logical(None) => Value::Null,
        dbf::Value::Logical(Some(value)) => Value::Logical(value),
        dbf::Value::Integer(value) => Value::Number(f64::from(value)),
        dbf::Value::Currency(value) => Value::Number(value as f64 / 10_000.0),
        dbf::Value::Bytes(raw) if field.kind == b'C' => {
            let text = match area.table.code_page() {
                Some(1252) => decode_windows_1252(raw),
                None if area.table.code_page_mark == 0 => decode_windows_1252(raw),
                Some(page) => crate::text::CodePage::try_from(page)
                    .and_then(|page| page.decode(raw))
                    .map_err(|err| Error::new(line, err.to_string()))?,
                None => return Err(fail("unsupported DBF code page")),
            };
            Value::Character(text.into())
        }
        dbf::Value::Bytes(raw) if field.kind == b'M' => {
            Value::Character(dbf::read_memo(area.memo(), raw).map_err(fail)?.into())
        }
        dbf::Value::Bytes(_) if field.kind == b'G' => Value::Character("".into()),
        dbf::Value::Bytes(raw) if field.kind == b'T' && raw.len() == 8 => {
            use super::stdlib::math_date::{VfpDate, VfpDateTime};
            let day = i32::from_le_bytes(raw[..4].try_into().expect("DateTime day width"));
            let ms = u32::from_le_bytes(raw[4..].try_into().expect("DateTime time width"));
            Value::DateTime(
                VfpDate::from_julian_day(day)
                    .and_then(|date| VfpDateTime::new(date, ms / 1000))
                    .ok_or_else(|| fail("invalid DateTime value"))?,
            )
        }
        dbf::Value::Bytes(raw) if field.kind == b'B' && raw.len() == 8 => finite(
            f64::from_le_bytes(raw.try_into().expect("double field width")),
            line,
        )?,
        dbf::Value::Bytes(raw) if field.kind == b'D' => {
            Value::Date(raw.try_into().map_err(|_| fail("invalid Date width"))?)
        }
        dbf::Value::Bytes(raw) if matches!(field.kind, b'N' | b'F') => {
            let text = std::str::from_utf8(raw)
                .map_err(|err| Error::new(line, err.to_string()))?
                .trim_ascii();
            if text.is_empty() {
                Value::Number(0.0)
            } else {
                let number = text
                    .parse::<f64>()
                    .map_err(|err| Error::new(line, err.to_string()))?;
                finite(number, line)?
            }
        }
        _ => {
            return Err(Error::new(
                line,
                format!("unsupported PRG field type for {}", field.name),
            ));
        }
    })
}

pub(super) fn date_literal(text: &str) -> Option<[u8; 8]> {
    let [year, month, day] = text.split('-').collect::<Vec<_>>().try_into().ok()?;
    if (year.len(), month.len(), day.len()) != (4, 2, 2)
        || ![year, month, day]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let y: u16 = year.parse().ok()?;
    let m: usize = month.parse::<usize>().ok()?.checked_sub(1)?;
    let d: u8 = day.parse().ok()?;
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let limit = *[
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
    .get(m)?;
    if y == 0 || !(1..=limit).contains(&d) {
        return None;
    }
    format!("{year}{month}{day}").into_bytes().try_into().ok()
}

pub(super) fn routine_names(runtime: &Runtime<'_, '_, '_>) -> HashSet<String> {
    let mut names: HashSet<_> = runtime.program.routines.keys().cloned().collect();
    names.extend(runtime.standard.dll_stubs.iter().cloned());
    if runtime.data.database().is_some() || !runtime.standard.procedures.is_empty() {
        names.insert(String::new());
    }
    names
}
