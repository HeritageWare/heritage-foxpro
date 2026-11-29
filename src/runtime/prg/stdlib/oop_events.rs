//! Standalone object metadata and event dispatch planning for Visual FoxPro 9.0 SP2.
//!
//! Evidence is specification-derived from the VFPX Help for [Collection], [ADDPROPERTY],
//! [Exception], and [event binding], and the Hacker's Guide for [DODEFAULT]. The tests
//! use synthetic inputs. The caller owns method execution and native object storage.
//!
//! [Collection]: https://www.vfphelp.com/vfp9/_5wn12pfys.htm
//! [ADDPROPERTY]: https://www.vfphelp.com/vfp9/_5wn12pp9r.htm
//! [Exception]: https://www.vfphelp.com/vfp9/_5wn12pg70.htm
//! [event binding]: https://www.vfphelp.com/vfp9/_5wn12p9ac.htm
//! [DODEFAULT]: https://hackfox.github.io/section4/s4g325.html

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

pub use super::arrays::MemberKind;
use super::arrays::{self, ArrayError, MemberContents, MemberDescriptor, VfpArray};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OopError {
    InvalidArgument,
    CollectionItemNotFound,
    DuplicateKey,
    KeyRequired,
    KeyNotAllowed,
    InvalidPropertyName,
    PropertyNotFound,
    ReadOnlyProperty,
    InvalidArrayDimensions,
    ArraySubscript,
    MemberNotPublic,
    DuplicateMember,
    InvalidClassName,
    ClassNotFound,
    DuplicateClass,
    EmptyCannotBeSubclassed,
    InvalidDefaultTarget,
    EventArgumentsByReference,
    TooManyArguments,
}

impl OopError {
    /// A Visual FoxPro error number where the public Help identifies one.
    pub const fn code(self) -> Option<u16> {
        match self {
            Self::InvalidArgument => Some(11),
            Self::CollectionItemNotFound => Some(2061),
            Self::DuplicateKey => Some(2062),
            Self::KeyRequired => Some(2063),
            Self::KeyNotAllowed => Some(2064),
            Self::InvalidPropertyName => Some(1470),
            Self::PropertyNotFound => Some(1734),
            Self::ReadOnlyProperty => Some(1743),
            Self::InvalidArrayDimensions => Some(230),
            Self::ArraySubscript => Some(1234),
            _ => None,
        }
    }
}

impl fmt::Display for OopError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidArgument => "Invalid function argument",
            Self::CollectionItemNotFound => "Collection item was not found",
            Self::DuplicateKey => "The collection key already exists",
            Self::KeyRequired => "The collection requires a key",
            Self::KeyNotAllowed => "The collection does not accept a key",
            Self::InvalidPropertyName => "Invalid property name",
            Self::PropertyNotFound => "Property was not found",
            Self::ReadOnlyProperty => "The property is read-only",
            Self::InvalidArrayDimensions => "Invalid array dimensions",
            Self::ArraySubscript => "Array subscript is outside the defined range",
            Self::MemberNotPublic => "The member is not public",
            Self::DuplicateMember => "The class member already exists",
            Self::InvalidClassName => "Invalid class name",
            Self::ClassNotFound => "Class was not found",
            Self::DuplicateClass => "The class already exists in this library",
            Self::EmptyCannotBeSubclassed => "Empty cannot be subclassed",
            Self::InvalidDefaultTarget => "DODEFAULT requires a defining class member",
            Self::EventArgumentsByReference => "A bound event cannot pass arguments by reference",
            Self::TooManyArguments => "Too many arguments for the event or delegate",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for OopError {}

/// A one-based collection position or a case-sensitive key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexOrKey<'a> {
    Index(isize),
    Key(&'a str),
}

/// GetKey returns a string for an existing numeric position and an index for a key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GetKeyResult<'a> {
    Key(&'a str),
    Index(usize),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum KeySort {
    #[default]
    Index = 0,
    IndexDesc = 1,
    KeyAsc = 2,
    KeyDesc = 3,
}

impl TryFrom<u8> for KeySort {
    type Error = OopError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Index),
            1 => Ok(Self::IndexDesc),
            2 => Ok(Self::KeyAsc),
            3 => Ok(Self::KeyDesc),
            _ => Err(OopError::InvalidArgument),
        }
    }
}

/// A collection with stable positional indexing and configurable enumeration order.
#[derive(Clone, Debug)]
pub struct VfpCollection<T = VfpValue> {
    entries: Vec<(Option<String>, T)>,
    pub key_sort: KeySort,
}

impl<T> Default for VfpCollection<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            key_sort: KeySort::Index,
        }
    }
}

impl<T> VfpCollection<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    pub fn add(
        &mut self,
        item: T,
        key: Option<String>,
        before: Option<IndexOrKey<'_>>,
        after: Option<IndexOrKey<'_>>,
    ) -> Result<(), OopError> {
        if key.as_deref() == Some("") || before.is_some() && after.is_some() {
            return Err(OopError::InvalidArgument);
        }
        if let Some((first_key, _)) = self.entries.first() {
            match (first_key.is_some(), key.is_some()) {
                (true, false) => return Err(OopError::KeyRequired),
                (false, true) => return Err(OopError::KeyNotAllowed),
                _ => {}
            }
        }
        if let Some(key) = &key {
            if self.offset(IndexOrKey::Key(key)).is_some() {
                return Err(OopError::DuplicateKey);
            }
        } else if before.is_some() || after.is_some() {
            return Err(OopError::InvalidArgument);
        }
        let offset = match (before, after) {
            (Some(anchor), _) => self.required_offset(anchor)?,
            (_, Some(anchor)) => self.required_offset(anchor)? + 1,
            _ => self.count(),
        };
        self.entries.insert(offset, (key, item));
        Ok(())
    }

    /// Removes a single item, or all items when given index -1.
    pub fn remove(&mut self, index_or_key: IndexOrKey<'_>) -> Result<(), OopError> {
        if index_or_key == IndexOrKey::Index(-1) {
            self.entries.clear();
        } else {
            let offset = self.required_offset(index_or_key)?;
            self.entries.remove(offset);
        }
        Ok(())
    }

    pub fn item(&self, index_or_key: IndexOrKey<'_>) -> Result<&T, OopError> {
        Ok(&self.entries[self.required_offset(index_or_key)?].1)
    }

    /// Unkeyed items yield an empty string. A missing index or key yields zero
    /// in this API. VFPX Help specifies an empty string for a missing index.
    pub fn get_key(&self, index_or_key: IndexOrKey<'_>) -> GetKeyResult<'_> {
        let Some(offset) = self.offset(index_or_key) else {
            return GetKeyResult::Index(0);
        };
        match index_or_key {
            IndexOrKey::Index(_) => {
                GetKeyResult::Key(self.entries[offset].0.as_deref().unwrap_or_default())
            }
            IndexOrKey::Key(_) => GetKeyResult::Index(offset + 1),
        }
    }

    /// Enumerates items in KeySort order. Numeric lookup always uses insertion positions.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &T> + '_ {
        let mut entries: Vec<_> = self.entries.iter().collect();
        if matches!(self.key_sort, KeySort::KeyAsc | KeySort::KeyDesc)
            && self.entries.first().is_some_and(|(key, _)| key.is_some())
        {
            entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        }
        if matches!(self.key_sort, KeySort::IndexDesc | KeySort::KeyDesc) {
            entries.reverse();
        }
        entries.into_iter().map(|(_, item)| item)
    }

    fn offset(&self, index_or_key: IndexOrKey<'_>) -> Option<usize> {
        match index_or_key {
            IndexOrKey::Index(index) => {
                one_based_offset(usize::try_from(index).ok()?, self.count())
            }
            IndexOrKey::Key(key) => self
                .entries
                .iter()
                .position(|(stored, _)| stored.as_deref() == Some(key)),
        }
    }

    fn required_offset(&self, index_or_key: IndexOrKey<'_>) -> Result<usize, OopError> {
        self.offset(index_or_key)
            .ok_or(OopError::CollectionItemNotFound)
    }
}

fn one_based_offset(index: usize, len: usize) -> Option<usize> {
    index.checked_sub(1).filter(|&offset| offset < len)
}

/// An object identity within the running process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ObjectId(u64);

#[derive(Clone, Debug, PartialEq)]
pub enum VfpValue {
    Character(Arc<str>),
    Number(f64),
    Logical(bool),
    Date([u8; 8]),
    DateTime([u8; 14]),
    Currency(i64),
    Binary(Arc<[u8]>),
    Object(ObjectId),
    Null,
}

impl From<&str> for VfpValue {
    fn from(value: &str) -> Self {
        Self::Character(value.into())
    }
}

impl From<bool> for VfpValue {
    fn from(value: bool) -> Self {
        Self::Logical(value)
    }
}

impl From<i32> for VfpValue {
    fn from(value: i32) -> Self {
        Self::Number(value.into())
    }
}

impl From<ObjectId> for VfpValue {
    fn from(value: ObjectId) -> Self {
        Self::Object(value)
    }
}

const FALSE: VfpValue = VfpValue::Logical(false);

/// An array property with one-based linear and two-dimensional access.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyArray {
    rows: usize,
    columns: Option<usize>,
    cells: Vec<VfpValue>,
}

impl PropertyArray {
    pub fn new(rows: usize, columns: Option<usize>, initial: VfpValue) -> Result<Self, OopError> {
        let count = rows
            .checked_mul(columns.unwrap_or(1))
            .filter(|&count| count > 0 && count <= i32::MAX as usize / size_of::<VfpValue>())
            .ok_or(OopError::InvalidArrayDimensions)?;
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(count)
            .map_err(|_| OopError::InvalidArrayDimensions)?;
        cells.resize(count, initial);
        Ok(Self {
            rows,
            columns,
            cells,
        })
    }

    pub fn dimensions(&self) -> (usize, Option<usize>) {
        (self.rows, self.columns)
    }

    /// Omitting column uses a linear subscript in row-major order.
    pub fn get(&self, row: usize, column: Option<usize>) -> Result<&VfpValue, OopError> {
        Ok(&self.cells[self.offset(row, column)?])
    }

    fn offset(&self, row: usize, column: Option<usize>) -> Result<usize, OopError> {
        let subscript = |index, len| one_based_offset(index, len).ok_or(OopError::ArraySubscript);
        if let Some(column) = column {
            let columns = self.columns.ok_or(OopError::ArraySubscript)?;
            Ok(subscript(row, self.rows)? * columns + subscript(column, columns)?)
        } else {
            subscript(row, self.cells.len())
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValue {
    Scalar(VfpValue),
    Array(PropertyArray),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Visibility {
    #[default]
    Public,
    Protected,
    Hidden,
}

/// Callable argument metadata used when planning an event invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MethodParameters {
    pub count: usize,
    pub by_reference: bool,
}

#[derive(Clone, Debug)]
pub struct Member {
    name: String,
    kind: MemberKind,
    visibility: Visibility,
    initial_value: Option<PropertyValue>,
    read_only: bool,
    user_defined: bool,
    parameters: Option<MethodParameters>,
}

impl Member {
    fn new(name: impl Into<String>, kind: MemberKind) -> Self {
        Self {
            name: name.into(),
            kind,
            visibility: Visibility::Public,
            initial_value: None,
            read_only: false,
            user_defined: true,
            parameters: None,
        }
    }

    pub fn property(name: impl Into<String>, value: impl Into<VfpValue>) -> Self {
        Self {
            initial_value: Some(PropertyValue::Scalar(value.into())),
            ..Self::new(name, MemberKind::Property)
        }
    }

    pub fn array_property(name: impl Into<String>, value: PropertyArray) -> Self {
        Self {
            initial_value: Some(PropertyValue::Array(value)),
            ..Self::new(name, MemberKind::Property)
        }
    }

    pub fn method(name: impl Into<String>) -> Self {
        Self::new(name, MemberKind::Method)
    }

    pub fn event(name: impl Into<String>) -> Self {
        Self::new(name, MemberKind::Event)
    }

    pub fn child_object(name: impl Into<String>) -> Self {
        Self::new(name, MemberKind::Object)
    }

    pub fn with_visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    pub fn with_parameters(mut self, parameters: MethodParameters) -> Self {
        self.parameters = Some(parameters);
        self
    }

    fn native(mut self) -> Self {
        self.user_defined = false;
        self
    }
}

fn callable(kind: MemberKind) -> bool {
    matches!(kind, MemberKind::Method | MemberKind::Event)
}

fn valid_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Metadata exposed by Class, ParentClass, BaseClass, and ClassLibrary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassMetadata {
    pub class: String,
    pub parent_class: String,
    pub base_class: String,
    pub class_library: String,
}

#[derive(Clone, Debug)]
struct InstanceMember {
    definition: Member,
    value: Option<PropertyValue>,
    inherited: bool,
    dynamic: bool,
}

impl InstanceMember {
    fn new(mut definition: Member, inherited: bool, dynamic: bool) -> Self {
        let value = definition.initial_value.take();
        if let Some(PropertyValue::Scalar(scalar)) = &value {
            definition.initial_value = Some(PropertyValue::Scalar(scalar.clone()));
        }
        Self {
            value,
            definition,
            inherited,
            dynamic,
        }
    }

    fn changed(&self) -> bool {
        matches!(
            (&self.value, &self.definition.initial_value),
            (Some(PropertyValue::Scalar(value)), Some(PropertyValue::Scalar(initial))) if value != initial
        )
    }

    fn writable(&self) -> Result<(), OopError> {
        if self.definition.visibility != Visibility::Public {
            return Err(OopError::PropertyNotFound);
        }
        if self.definition.read_only {
            return Err(OopError::ReadOnlyProperty);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PemStatus {
    Logical(bool),
    Type(MemberKind),
}

impl PemStatus {
    /// The character result of PEMSTATUS attribute 3.
    pub const fn type_name(self) -> Option<&'static str> {
        match self {
            Self::Type(MemberKind::Property) => Some("Property"),
            Self::Type(MemberKind::Event) => Some("Event"),
            Self::Type(MemberKind::Method) => Some("Method"),
            Self::Type(MemberKind::Object) => Some("Object"),
            Self::Logical(_) => None,
        }
    }
}

/// A native Empty instance or an instance populated by a class registry.
#[derive(Debug)]
pub struct DynamicObject {
    identity: Arc<ObjectId>,
    metadata: ClassMetadata,
    members: BTreeMap<String, InstanceMember>,
}

impl DynamicObject {
    pub fn empty() -> Self {
        Self::new(ClassMetadata {
            class: "Empty".into(),
            parent_class: String::new(),
            base_class: "Empty".into(),
            class_library: String::new(),
        })
    }

    fn new(metadata: ClassMetadata) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            identity: Arc::new(ObjectId(NEXT_ID.fetch_add(1, Ordering::Relaxed))),
            metadata,
            members: BTreeMap::new(),
        }
    }

    pub fn id(&self) -> ObjectId {
        *self.identity
    }

    pub fn class_metadata(&self) -> &ClassMetadata {
        &self.metadata
    }

    /// Adds a public property or updates an existing writable property.
    /// Parentheses or brackets may specify one or two array dimensions.
    pub fn add_property(
        &mut self,
        declaration: &str,
        value: Option<VfpValue>,
    ) -> Result<bool, OopError> {
        let (name, dimensions) = property_declaration(declaration)?;
        if self
            .member("AddProperty")
            .is_some_and(|member| member.definition.visibility != Visibility::Public)
        {
            return Ok(false);
        }
        let key = name.to_ascii_lowercase();
        if let Some(member) = self.members.get_mut(&key) {
            member.writable()?;
            match &mut member.value {
                Some(PropertyValue::Array(array)) => {
                    let initial = value.unwrap_or(FALSE);
                    if let Some((rows, columns)) = dimensions {
                        *array = PropertyArray::new(rows, columns, initial)?;
                    } else {
                        array.cells.fill(initial);
                    }
                }
                Some(PropertyValue::Scalar(current)) if dimensions.is_none() => {
                    if let Some(value) = value {
                        *current = value;
                    }
                }
                _ => return Ok(false),
            }
        } else {
            let value = value.unwrap_or(FALSE);
            let definition = if let Some((rows, columns)) = dimensions {
                Member::array_property(name, PropertyArray::new(rows, columns, value)?)
            } else {
                Member::property(name, value)
            };
            self.members
                .insert(key, InstanceMember::new(definition, false, true));
        }
        Ok(true)
    }

    /// Removes a public property created on this instance.
    pub fn remove_property(&mut self, name: &str) -> bool {
        let key = name.to_ascii_lowercase();
        if self.members.get(&key).is_some_and(|member| {
            member.dynamic && member.definition.visibility == Visibility::Public
        }) {
            self.members.remove(&key);
            true
        } else {
            false
        }
    }

    pub fn property(&self, name: &str) -> Result<&PropertyValue, OopError> {
        self.member(name)
            .filter(|member| member.definition.visibility == Visibility::Public)
            .and_then(|member| member.value.as_ref())
            .ok_or(OopError::PropertyNotFound)
    }

    pub fn set_property(&mut self, name: &str, value: VfpValue) -> Result<(), OopError> {
        match self.writable_property(name)? {
            PropertyValue::Scalar(current) => {
                *current = value;
                Ok(())
            }
            PropertyValue::Array(_) => Err(OopError::InvalidArgument),
        }
    }

    pub fn set_array_element(
        &mut self,
        name: &str,
        row: usize,
        column: Option<usize>,
        value: VfpValue,
    ) -> Result<(), OopError> {
        let PropertyValue::Array(array) = self.writable_property(name)? else {
            return Err(OopError::InvalidArgument);
        };
        let offset = array.offset(row, column)?;
        array.cells[offset] = value;
        Ok(())
    }

    pub fn pem_status(&self, name: &str, attribute: u8) -> Result<PemStatus, OopError> {
        if attribute > 6 {
            return Err(OopError::InvalidArgument);
        }
        let member = self.member(name);
        if attribute == 5 {
            return Ok(PemStatus::Logical(member.is_some_and(|member| {
                member.definition.user_defined || member.definition.visibility != Visibility::Hidden
            })));
        }
        let member = member.ok_or(OopError::PropertyNotFound)?;
        let definition = &member.definition;
        Ok(match attribute {
            0 => PemStatus::Logical(member.changed()),
            1 => {
                PemStatus::Logical(definition.kind == MemberKind::Property && definition.read_only)
            }
            2 => PemStatus::Logical(definition.visibility == Visibility::Protected),
            3 => PemStatus::Type(definition.kind),
            4 => PemStatus::Logical(definition.user_defined),
            6 => PemStatus::Logical(member.inherited),
            _ => unreachable!("attribute already handled"),
        })
    }

    /// Returns the native AMEMBERS layouts for selectors 0, 1, and 2.
    pub fn amembers(&self, flag: u8) -> Result<Option<VfpArray>, ArrayError> {
        let contents = match flag {
            0 => MemberContents::Properties,
            1 => MemberContents::Typed,
            2 => MemberContents::ChildObjects,
            _ => return Err(ArrayError::InvalidArgument),
        };
        let descriptors: Vec<_> = self
            .members
            .values()
            .filter(|member| {
                member.definition.user_defined || member.definition.visibility != Visibility::Hidden
            })
            .map(|member| MemberDescriptor {
                name: &member.definition.name,
                kind: member.definition.kind,
                invocation: "",
                signature: "",
                help: "",
            })
            .collect();
        arrays::amembers(&descriptors, contents)
    }

    fn member(&self, name: &str) -> Option<&InstanceMember> {
        self.members.get(&name.to_ascii_lowercase())
    }

    fn writable_property(&mut self, name: &str) -> Result<&mut PropertyValue, OopError> {
        let member = self
            .members
            .get_mut(&name.to_ascii_lowercase())
            .ok_or(OopError::PropertyNotFound)?;
        member.writable()?;
        member.value.as_mut().ok_or(OopError::PropertyNotFound)
    }
}

type ArrayDimensions = (usize, Option<usize>);

fn property_declaration(declaration: &str) -> Result<(&str, Option<ArrayDimensions>), OopError> {
    let declaration = declaration.trim();
    let (name, dimensions) = if let Some((name, suffix)) = declaration.split_once(['(', '[']) {
        let closing = if declaration.as_bytes()[name.len()] == b'(' {
            ')'
        } else {
            ']'
        };
        let dimensions = suffix
            .strip_suffix(closing)
            .ok_or(OopError::InvalidPropertyName)?;
        let parse = |value: &str| {
            value
                .trim()
                .parse::<usize>()
                .map_err(|_| OopError::InvalidArrayDimensions)
        };
        let (rows, columns) = match dimensions.split_once(',') {
            Some((rows, columns)) => (parse(rows)?, Some(parse(columns)?)),
            None => (parse(dimensions)?, None),
        };
        (name.trim_end(), Some((rows, columns)))
    } else {
        (declaration, None)
    };
    if !valid_identifier(name) {
        return Err(OopError::InvalidPropertyName);
    }
    Ok((name, dimensions))
}

/// The error information carried by a Visual FoxPro Exception instance.
#[derive(Clone, Debug, PartialEq)]
pub struct VfpException {
    pub error_no: i32,
    pub message: String,
    pub procedure: String,
    pub line_no: usize,
    pub line_contents: String,
    pub details: Option<String>,
    pub stack_level: usize,
    pub user_value: VfpValue,
}

impl Default for VfpException {
    fn default() -> Self {
        Self {
            error_no: 0,
            message: String::new(),
            procedure: String::new(),
            line_no: 0,
            line_contents: String::new(),
            details: None,
            stack_level: 0,
            user_value: VfpValue::Null,
        }
    }
}

impl VfpException {
    pub fn property(&self, name: &str) -> Option<VfpValue> {
        self.properties()
            .into_iter()
            .find_map(|(field, value)| field.eq_ignore_ascii_case(name).then_some(value))
    }

    fn properties(&self) -> [(&'static str, VfpValue); 8] {
        [
            ("ErrorNo", self.error_no.into()),
            ("Message", self.message.as_str().into()),
            ("Procedure", self.procedure.as_str().into()),
            ("LineNo", VfpValue::Number(self.line_no as f64)),
            ("LineContents", self.line_contents.as_str().into()),
            (
                "Details",
                self.details
                    .as_deref()
                    .map_or(VfpValue::Null, VfpValue::from),
            ),
            ("StackLevel", VfpValue::Number(self.stack_level as f64)),
            ("UserValue", self.user_value.clone()),
        ]
    }
}

/// A class definition supplied by a PRG or class-library loader.
#[derive(Clone, Debug)]
pub struct ClassDefinition {
    pub name: String,
    pub parent_class: String,
    pub parent_library: Option<String>,
    pub class_library: String,
    pub members: Vec<Member>,
    pub protected: Vec<String>,
    pub hidden: Vec<String>,
}

impl ClassDefinition {
    pub fn new(name: impl Into<String>, parent_class: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            parent_class: parent_class.into(),
            parent_library: None,
            class_library: String::new(),
            members: Vec::new(),
            protected: Vec::new(),
            hidden: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct RegisteredClass {
    name: String,
    library: String,
    library_key: String,
    parent: Option<Arc<Self>>,
    declared: BTreeMap<String, Member>,
    visibility: BTreeMap<String, Visibility>,
}

impl RegisteredClass {
    fn ancestors(&self) -> impl Iterator<Item = &Self> {
        std::iter::successors(Some(self), |class| class.parent.as_deref())
    }

    fn effective_members(&self) -> BTreeMap<String, InstanceMember> {
        let hierarchy: Vec<_> = self.ancestors().collect();
        let mut members = BTreeMap::<String, InstanceMember>::new();
        for class in hierarchy.into_iter().rev() {
            for (name, definition) in &class.declared {
                members.insert(
                    name.clone(),
                    InstanceMember::new(definition.clone(), !std::ptr::eq(self, class), false),
                );
            }
            for (name, &visibility) in &class.visibility {
                if let Some(member) = members.get_mut(name) {
                    member.definition.visibility = visibility;
                }
            }
        }
        members
    }

    fn method_targets<'a>(&'a self, name: &'a str) -> impl Iterator<Item = MethodTarget> + 'a {
        self.ancestors().filter_map(move |class| {
            let member = class
                .declared
                .get(name)
                .filter(|member| callable(member.kind))?;
            let visibility = class
                .visibility
                .get(name)
                .copied()
                .unwrap_or(member.visibility);
            if !std::ptr::eq(class, self) && visibility == Visibility::Hidden {
                return None;
            }
            Some(MethodTarget {
                class: class.name.clone(),
                class_library: class.library.clone(),
                member: member.name.clone(),
                kind: member.kind,
                visibility,
            })
        })
    }
}

/// A callable member together with the class that implements it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MethodTarget {
    pub class: String,
    pub class_library: String,
    pub member: String,
    pub kind: MemberKind,
    pub visibility: Visibility,
}

/// Resolves registered class definitions and builds independent object instances.
#[derive(Debug)]
pub struct ClassRegistry {
    classes: Vec<Arc<RegisteredClass>>,
}

impl Default for ClassRegistry {
    fn default() -> Self {
        let classes = ["Empty", "Custom", "Collection", "Exception"]
            .into_iter()
            .map(|name| {
                Arc::new(RegisteredClass {
                    name: name.into(),
                    library: String::new(),
                    library_key: String::new(),
                    parent: None,
                    declared: native_members(name),
                    visibility: BTreeMap::new(),
                })
            })
            .collect();
        Self { classes }
    }
}

impl ClassRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parents must be registered first. An unqualified parent is resolved in the
    /// child's library, then among classes visible to CREATEOBJECT.
    pub fn register(&mut self, definition: ClassDefinition) -> Result<(), OopError> {
        if !valid_identifier(&definition.name) || !valid_identifier(&definition.parent_class) {
            return Err(OopError::InvalidClassName);
        }
        if self
            .find_class(&definition.name, Some(&definition.class_library))
            .is_some()
            || self.classes.iter().any(|class| {
                class.parent.is_none() && class.name.eq_ignore_ascii_case(&definition.name)
            })
        {
            return Err(OopError::DuplicateClass);
        }
        let parent = if let Some(library) = &definition.parent_library {
            self.find_class(&definition.parent_class, Some(library))
        } else {
            self.find_class(&definition.parent_class, Some(&definition.class_library))
                .or_else(|| self.find_class(&definition.parent_class, None))
        }
        .ok_or(OopError::ClassNotFound)?;
        if parent.name.eq_ignore_ascii_case("Empty") {
            return Err(OopError::EmptyCannotBeSubclassed);
        }

        let mut declared = BTreeMap::new();
        for mut member in definition.members {
            if !valid_identifier(&member.name) {
                return Err(OopError::InvalidPropertyName);
            }
            let name = member.name.to_ascii_lowercase();
            if let Some(inherited) = parent
                .ancestors()
                .find_map(|class| class.declared.get(&name))
            {
                if member.kind != inherited.kind
                    && !(callable(member.kind) && callable(inherited.kind))
                {
                    return Err(OopError::DuplicateMember);
                }
                if inherited.read_only && !inherited.user_defined {
                    return Err(OopError::ReadOnlyProperty);
                }
                member.kind = inherited.kind;
                member.user_defined = inherited.user_defined;
                member.read_only |= inherited.read_only;
            }
            if declared.insert(name, member).is_some() {
                return Err(OopError::DuplicateMember);
            }
        }
        let mut visibility = BTreeMap::new();
        for (limit, names) in [
            (Visibility::Protected, definition.protected),
            (Visibility::Hidden, definition.hidden),
        ] {
            for name in names {
                let key = name.to_ascii_lowercase();
                if !declared.contains_key(&key)
                    && !parent
                        .ancestors()
                        .any(|class| class.declared.contains_key(&key))
                {
                    return Err(OopError::PropertyNotFound);
                }
                if visibility
                    .insert(key, limit)
                    .is_some_and(|previous| previous != limit)
                {
                    return Err(OopError::InvalidArgument);
                }
            }
        }

        self.classes.push(Arc::new(RegisteredClass {
            name: definition.name,
            library_key: library_key(&definition.class_library),
            library: definition.class_library,
            parent: Some(Arc::clone(parent)),
            declared,
            visibility,
        }));
        Ok(())
    }

    /// Instantiates a class from the registered scope. Later libraries take precedence.
    pub fn create_object(&self, class: &str) -> Result<DynamicObject, OopError> {
        self.instantiate(class, None)
    }

    /// Instantiates a class in an explicitly named, already registered library.
    pub fn new_object(&self, class: &str, library: &str) -> Result<DynamicObject, OopError> {
        self.instantiate(class, Some(library))
    }

    /// Lists the implementations available from the most derived class through its base.
    pub fn method_chain(
        &self,
        class: &str,
        library: Option<&str>,
        method: &str,
    ) -> Result<Vec<MethodTarget>, OopError> {
        let class = self
            .find_class(class, library)
            .ok_or(OopError::ClassNotFound)?;
        let name = method.to_ascii_lowercase();
        Ok(class.method_targets(&name).collect())
    }

    /// Resolves an externally callable method or event.
    pub fn resolve_method(
        &self,
        class: &str,
        library: Option<&str>,
        method: &str,
    ) -> Result<Option<MethodTarget>, OopError> {
        let class = self
            .find_class(class, library)
            .ok_or(OopError::ClassNotFound)?;
        let name = method.to_ascii_lowercase();
        let declaration = class
            .ancestors()
            .find_map(|ancestor| ancestor.declared.get(&name));
        let Some(member) = declaration.filter(|member| callable(member.kind)) else {
            return Ok(None);
        };
        let visibility = class
            .ancestors()
            .find_map(|ancestor| {
                ancestor
                    .visibility
                    .get(&name)
                    .copied()
                    .or_else(|| ancestor.declared.get(&name).map(|member| member.visibility))
            })
            .unwrap_or(member.visibility);
        if visibility != Visibility::Public {
            return Err(OopError::MemberNotPublic);
        }
        Ok(class.method_targets(&name).next())
    }

    /// Resolves DODEFAULT relative to the class that supplied the running implementation.
    pub fn do_default(&self, current: &MethodTarget) -> Result<Option<MethodTarget>, OopError> {
        let class = self
            .find_class(&current.class, Some(&current.class_library))
            .ok_or(OopError::ClassNotFound)?;
        let name = current.member.to_ascii_lowercase();
        if !class
            .declared
            .get(&name)
            .is_some_and(|member| member.kind == current.kind && callable(member.kind))
        {
            return Err(OopError::InvalidDefaultTarget);
        }
        Ok(class.method_targets(&name).nth(1))
    }

    fn find_class(&self, name: &str, library: Option<&str>) -> Option<&Arc<RegisteredClass>> {
        let library = library.map(library_key);
        self.classes.iter().rev().find(|class| {
            class.name.eq_ignore_ascii_case(name)
                && library
                    .as_ref()
                    .is_none_or(|library| *library == class.library_key)
        })
    }

    fn instantiate(&self, name: &str, library: Option<&str>) -> Result<DynamicObject, OopError> {
        let class = self
            .find_class(name, library)
            .ok_or(OopError::ClassNotFound)?;
        let base = class
            .ancestors()
            .last()
            .expect("a class is its own first ancestor");
        let parent_class = class
            .parent
            .as_ref()
            .map_or("", |parent| parent.name.as_str());
        let mut instance = DynamicObject::new(ClassMetadata {
            class: class.name.clone(),
            parent_class: parent_class.into(),
            base_class: base.name.clone(),
            class_library: class.library.clone(),
        });
        instance.members = class.effective_members();
        let has_explicit_name = class
            .ancestors()
            .take_while(|ancestor| ancestor.parent.is_some())
            .any(|ancestor| ancestor.declared.contains_key("name"));
        for (name, value) in [
            ("baseclass", base.name.as_str()),
            ("class", class.name.as_str()),
            ("classlibrary", class.library.as_str()),
            ("parentclass", parent_class),
            ("name", class.name.as_str()),
        ] {
            if name == "name" && has_explicit_name {
                continue;
            }
            if let Some(member) = instance.members.get_mut(name) {
                let value = PropertyValue::Scalar(value.into());
                member.definition.initial_value = Some(value.clone());
                member.value = Some(value);
            }
        }
        Ok(instance)
    }
}

fn library_key(library: &str) -> String {
    library.replace('\\', "/").to_ascii_lowercase()
}

fn native_members(class: &str) -> BTreeMap<String, Member> {
    if class == "Empty" {
        return BTreeMap::new();
    }

    let mut members = Vec::new();
    members.extend(
        ["BaseClass", "Class", "ClassLibrary", "ParentClass"]
            .map(|name| Member::property(name, "").read_only()),
    );
    members.extend(["Comment", "Name", "Tag"].map(|name| Member::property(name, "")));
    members.push(Member::property("Parent", VfpValue::Null).read_only());
    members.extend(
        [
            "AddProperty",
            "ReadExpression",
            "ReadMethod",
            "ResetToDefault",
            "SaveAsClass",
            "WriteExpression",
            "WriteMethod",
        ]
        .map(Member::method),
    );
    members.extend(["Destroy", "Error", "Init"].map(Member::event));
    match class {
        "Collection" => {
            members.push(Member::property("Count", 0).read_only());
            members.push(Member::property("KeySort", 0));
            members.extend(["Add", "GetKey", "Item", "Remove"].map(Member::method));
        }
        "Exception" => {
            members.extend(
                VfpException::default()
                    .properties()
                    .map(|(name, value)| Member::property(name, value)),
            );
        }
        _ => {}
    }
    members
        .into_iter()
        .map(|member| (member.name.to_ascii_lowercase(), member.native()))
        .collect()
}

/// Additive object binding flags used by this dispatch planner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EventFlags(u8);

impl EventFlags {
    pub const BEFORE: Self = Self(0);
    pub const AFTER: Self = Self(1);
    /// This planner's object-binding contract selects method-call triggers with bit 2.
    /// VFPX Help uses this bit to exclude simple method-call triggers.
    pub const REQUIRE_METHOD_CALL: Self = Self(2);
    /// Suppresses this delegate on nested dispatch of the same source member.
    /// VFPX Help describes bit 4 for Windows messages.
    pub const PREVENT_RECURSION: Self = Self(4);

    pub const fn bits(self) -> u8 {
        self.0
    }

    const fn contains(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
}

impl TryFrom<u8> for EventFlags {
    type Error = OopError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value & !7 != 0 {
            Err(OopError::InvalidArgument)
        } else {
            Ok(Self(value))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum EventTrigger {
    System = 0,
    RaiseEvent = 1,
    MethodCall = 2,
}

/// Context available during a dispatch, corresponding to AEVENTS(0).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventContext {
    pub source: ObjectId,
    pub event: String,
    pub trigger: EventTrigger,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EventBindingFilter {
    #[default]
    Both,
    Source,
    Handler,
}

/// A row returned when querying the bindings attached to an object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventBindingRow {
    pub other_is_source: bool,
    pub other: ObjectId,
    pub event: String,
    pub delegate: String,
    pub flags: EventFlags,
}

#[derive(Debug)]
struct EventBinding {
    source: Weak<ObjectId>,
    source_id: ObjectId,
    event: String,
    handler: Weak<ObjectId>,
    handler_id: ObjectId,
    delegate: String,
    flags: EventFlags,
    parameters: Option<MethodParameters>,
}

impl EventBinding {
    fn live(&self) -> bool {
        self.source.strong_count() != 0 && self.handler.strong_count() != 0
    }

    fn matches_event(&self, source: ObjectId, event: &str) -> bool {
        self.source_id == source && self.event.eq_ignore_ascii_case(event)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvocationKind {
    BeforeDelegate,
    Native,
    AssignProperty,
    AfterDelegate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EventInvocation {
    pub kind: InvocationKind,
    pub target: ObjectId,
    pub member: String,
    pub arguments: Arc<[VfpValue]>,
}

/// Session-scoped object event bindings and execution context.
#[derive(Debug, Default)]
pub struct EventBinder {
    bindings: RefCell<Vec<EventBinding>>,
    active: RefCell<Vec<EventContext>>,
}

impl EventBinder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a public object member to a public callable and returns the binding count
    /// for that source member. Rebinding replaces the flags in place.
    pub fn bind_event(
        &self,
        source: &DynamicObject,
        event: &str,
        handler: &DynamicObject,
        delegate: &str,
        flags: Option<u8>,
    ) -> Result<usize, OopError> {
        let flags = EventFlags::try_from(flags.unwrap_or_default())?;
        let event = public_member(source, event)?;
        let delegate = public_member(handler, delegate)?;
        if event.kind == MemberKind::Object
            || !callable(delegate.kind)
            || (source.id() == handler.id() && event.name.eq_ignore_ascii_case(&delegate.name))
        {
            return Err(OopError::InvalidArgument);
        }

        let mut bindings = self.bindings.borrow_mut();
        bindings.retain(EventBinding::live);
        let mut count = 0;
        let mut rebound = false;
        for binding in bindings
            .iter_mut()
            .filter(|binding| binding.matches_event(source.id(), &event.name))
        {
            count += 1;
            if binding.handler_id == handler.id()
                && binding.delegate.eq_ignore_ascii_case(&delegate.name)
            {
                binding.flags = flags;
                rebound = true;
            }
        }
        if !rebound {
            bindings.push(EventBinding {
                source: Arc::downgrade(&source.identity),
                source_id: source.id(),
                event: event.name.clone(),
                handler: Arc::downgrade(&handler.identity),
                handler_id: handler.id(),
                delegate: delegate.name.clone(),
                flags,
                parameters: delegate.parameters,
            });
            count += 1;
        }
        Ok(count)
    }

    /// Omitting all filters removes both incoming and outgoing bindings.
    /// An event filter selects outgoing bindings for that member.
    pub fn unbind_events(
        &self,
        source: &DynamicObject,
        event: Option<&str>,
        handler: Option<&DynamicObject>,
        delegate: Option<&str>,
    ) -> usize {
        let mut bindings = self.bindings.borrow_mut();
        bindings.retain(EventBinding::live);
        let previous = bindings.len();
        bindings.retain(|binding| {
            if event.is_none() && handler.is_none() && delegate.is_none() {
                binding.source_id != source.id() && binding.handler_id != source.id()
            } else {
                let matches = binding.source_id == source.id()
                    && event.is_none_or(|event| binding.event.eq_ignore_ascii_case(event))
                    && handler.is_none_or(|handler| binding.handler_id == handler.id())
                    && delegate
                        .is_none_or(|delegate| binding.delegate.eq_ignore_ascii_case(delegate));
                !matches
            }
        });
        previous - bindings.len()
    }

    pub fn aevents(
        &self,
        object: &DynamicObject,
        filter: Option<EventBindingFilter>,
    ) -> Vec<EventBindingRow> {
        let filter = filter.unwrap_or_default();
        let mut bindings = self.bindings.borrow_mut();
        bindings.retain(EventBinding::live);
        bindings
            .iter()
            .filter_map(|binding| {
                let (other_is_source, other) = if binding.source_id == object.id()
                    && filter != EventBindingFilter::Handler
                {
                    (false, binding.handler_id)
                } else if binding.handler_id == object.id() && filter != EventBindingFilter::Source
                {
                    (true, binding.source_id)
                } else {
                    return None;
                };
                Some(EventBindingRow {
                    other_is_source,
                    other,
                    event: binding.event.clone(),
                    delegate: binding.delegate.clone(),
                    flags: binding.flags,
                })
            })
            .collect()
    }

    pub fn current_event(&self) -> Option<EventContext> {
        self.active.borrow().last().cloned()
    }

    pub fn raise_event(
        &self,
        source: &DynamicObject,
        event: &str,
        args: &[VfpValue],
    ) -> Result<Vec<EventInvocation>, OopError> {
        self.event_plan(source, event, args, EventTrigger::RaiseEvent)
    }

    /// Builds the before, native, and after calls in execution order.
    pub fn event_plan(
        &self,
        source: &DynamicObject,
        event: &str,
        args: &[VfpValue],
        trigger: EventTrigger,
    ) -> Result<Vec<EventInvocation>, OopError> {
        let definition = public_member(source, event)?;
        let nested =
            self.active.borrow().iter().any(|active| {
                active.source == source.id() && active.event.eq_ignore_ascii_case(event)
            });
        if nested && trigger == EventTrigger::RaiseEvent {
            return Ok(Vec::new());
        }

        let (kind, arguments): (_, Arc<[VfpValue]>) = match definition.kind {
            MemberKind::Property => {
                let arguments = if trigger == EventTrigger::RaiseEvent {
                    let PropertyValue::Scalar(value) = source.property(event)? else {
                        return Err(OopError::InvalidArgument);
                    };
                    if !args.is_empty() {
                        return Err(OopError::InvalidArgument);
                    }
                    Arc::from([value.clone()])
                } else {
                    if args.len() != 1 {
                        return Err(OopError::InvalidArgument);
                    }
                    args.into()
                };
                if definition.read_only {
                    return Err(OopError::ReadOnlyProperty);
                }
                (InvocationKind::AssignProperty, arguments)
            }
            MemberKind::Event | MemberKind::Method => (InvocationKind::Native, args.into()),
            MemberKind::Object => return Err(OopError::InvalidArgument),
        };
        check_arguments(definition.parameters, arguments.len())?;
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut bindings = self.bindings.borrow_mut();
        bindings.retain(EventBinding::live);
        for binding in &*bindings {
            if !binding.matches_event(source.id(), event)
                || (nested && binding.flags.contains(EventFlags::PREVENT_RECURSION))
                || (trigger != EventTrigger::MethodCall
                    && binding.flags.contains(EventFlags::REQUIRE_METHOD_CALL))
            {
                continue;
            }
            if definition
                .parameters
                .is_some_and(|parameters| parameters.by_reference)
                || binding
                    .parameters
                    .is_some_and(|parameters| parameters.by_reference)
            {
                return Err(OopError::EventArgumentsByReference);
            }
            check_arguments(binding.parameters, arguments.len())?;
            let (phase, plan) = if binding.flags.contains(EventFlags::AFTER) {
                (InvocationKind::AfterDelegate, &mut after)
            } else {
                (InvocationKind::BeforeDelegate, &mut before)
            };
            plan.push(EventInvocation {
                kind: phase,
                target: binding.handler_id,
                member: binding.delegate.clone(),
                arguments: Arc::clone(&arguments),
            });
        }
        before.push(EventInvocation {
            kind,
            target: source.id(),
            member: definition.name.clone(),
            arguments,
        });
        before.extend(after);
        Ok(before)
    }

    /// Runs a caller-supplied executor with the dispatch context installed.
    /// Reentrant calls see that context. Changes to bindings affect later plans.
    pub fn dispatch_event<T>(
        &self,
        source: &DynamicObject,
        event: &str,
        args: &[VfpValue],
        trigger: EventTrigger,
        execute: impl FnOnce(&[EventInvocation]) -> T,
    ) -> Result<Option<T>, OopError> {
        let plan = self.event_plan(source, event, args, trigger)?;
        if plan.is_empty() {
            return Ok(None);
        }
        let source_call = plan
            .iter()
            .find(|invocation| {
                matches!(
                    invocation.kind,
                    InvocationKind::Native | InvocationKind::AssignProperty
                )
            })
            .expect("a nonempty plan includes the source");
        self.active.borrow_mut().push(EventContext {
            source: source.id(),
            event: source_call.member.clone(),
            trigger,
        });
        let _guard = EventContextGuard(&self.active);
        Ok(Some(execute(&plan)))
    }
}

fn public_member<'a>(object: &'a DynamicObject, name: &str) -> Result<&'a Member, OopError> {
    let definition = &object
        .member(name)
        .ok_or(OopError::InvalidArgument)?
        .definition;
    if definition.visibility != Visibility::Public {
        return Err(OopError::MemberNotPublic);
    }
    Ok(definition)
}

fn check_arguments(parameters: Option<MethodParameters>, count: usize) -> Result<(), OopError> {
    if parameters.is_some_and(|parameters| count > parameters.count) {
        Err(OopError::TooManyArguments)
    } else {
        Ok(())
    }
}

struct EventContextGuard<'a>(&'a RefCell<Vec<EventContext>>);

impl Drop for EventContextGuard<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod collection {
        use super::*;
        use IndexOrKey::{Index, Key};

        fn keyed() -> VfpCollection<i32> {
            let mut collection = VfpCollection::new();
            for (key, value) in [("b", 20), ("a", 10), ("c", 30)] {
                collection.add(value, Some(key.into()), None, None).unwrap();
            }
            collection
        }

        #[test]
        fn default_is_empty_in_ascending_index_order() {
            let collection = VfpCollection::<i32>::new();
            assert_eq!(collection.count(), 0);
            assert_eq!(collection.key_sort, KeySort::Index);
            assert_eq!(collection.iter().len(), 0);
        }

        #[test]
        fn positions_are_one_based() {
            let collection = keyed();
            assert_eq!(collection.item(Index(1)), Ok(&20));
            for index in [isize::MIN, -1, 0, 4, isize::MAX] {
                assert_eq!(
                    collection.item(Index(index)),
                    Err(OopError::CollectionItemNotFound)
                );
            }
        }

        #[test]
        fn key_matching_is_case_sensitive() {
            let mut collection = keyed();
            collection.add(100, Some("A".into()), None, None).unwrap();
            assert_eq!(collection.item(Key("a")), Ok(&10));
            assert_eq!(collection.item(Key("A")), Ok(&100));
            assert_eq!(
                collection.item(Key("B")),
                Err(OopError::CollectionItemNotFound)
            );
        }

        #[test]
        fn key_trailing_spaces_are_significant() {
            let mut collection = keyed();
            collection.add(25, Some("b ".into()), None, None).unwrap();
            assert_eq!(collection.item(Key("b")), Ok(&20));
            assert_eq!(collection.item(Key("b ")), Ok(&25));
        }

        #[test]
        fn get_key_returns_the_key_or_position_matching_its_input_type() {
            let collection = keyed();
            assert_eq!(collection.get_key(Index(2)), GetKeyResult::Key("a"));
            assert_eq!(collection.get_key(Key("a")), GetKeyResult::Index(2));
        }

        #[test]
        fn missing_keys_and_indices_return_zero() {
            let collection = keyed();
            assert_eq!(collection.get_key(Index(99)), GetKeyResult::Index(0));
            assert_eq!(collection.get_key(Key("missing")), GetKeyResult::Index(0));
        }

        #[test]
        fn unkeyed_item_returns_empty_key() {
            let mut collection = VfpCollection::new();
            collection.add(false, None, None, None).unwrap();
            assert_eq!(collection.item(Index(1)), Ok(&false));
            assert_eq!(collection.get_key(Index(1)), GetKeyResult::Key(""));
        }

        #[test]
        fn inserts_before_numeric_anchor_and_renumbers_later_items() {
            let mut collection = keyed();
            collection
                .add(15, Some("d".into()), Some(Index(2)), None)
                .unwrap();
            assert_eq!(collection.item(Index(2)), Ok(&15));
            assert_eq!(collection.get_key(Key("a")), GetKeyResult::Index(3));
        }

        #[test]
        fn inserts_after_key_anchor_including_the_last_item() {
            let mut collection = keyed();
            collection
                .add(15, Some("d".into()), None, Some(Key("a")))
                .unwrap();
            collection
                .add(35, Some("e".into()), None, Some(Key("c")))
                .unwrap();
            assert_eq!(collection.item(Index(3)), Ok(&15));
            assert_eq!(collection.item(Index(5)), Ok(&35));
        }

        #[test]
        fn before_and_after_are_mutually_exclusive() {
            let mut collection = keyed();
            assert_eq!(
                collection.add(1, Some("d".into()), Some(Index(1)), Some(Index(3))),
                Err(OopError::InvalidArgument)
            );
            assert_eq!(collection.count(), 3);
        }

        #[test]
        fn anchors_must_exist() {
            let mut collection = keyed();
            assert_eq!(
                collection.add(1, Some("d".into()), None, Some(Key("D"))),
                Err(OopError::CollectionItemNotFound)
            );
            assert_eq!(
                collection.add(1, Some("d".into()), Some(Index(4)), None),
                Err(OopError::CollectionItemNotFound)
            );
            assert_eq!(collection.count(), 3);
        }

        #[test]
        fn unkeyed_collection_rejects_positional_insert() {
            let mut collection = VfpCollection::new();
            collection.add(1, None, None, None).unwrap();
            assert_eq!(
                collection.add(2, None, Some(Index(1)), None),
                Err(OopError::InvalidArgument)
            );
        }

        #[test]
        fn keyed_collection_rejects_unkeyed_entries() {
            let mut collection = keyed();
            assert_eq!(
                collection.add(40, None, None, None),
                Err(OopError::KeyRequired)
            );
            assert_eq!(OopError::KeyRequired.code(), Some(2063));
        }

        #[test]
        fn unkeyed_collection_rejects_keyed_entries() {
            let mut collection = VfpCollection::new();
            collection.add(1, None, None, None).unwrap();
            assert_eq!(
                collection.add(2, Some("key".into()), None, None),
                Err(OopError::KeyNotAllowed)
            );
            assert_eq!(OopError::KeyNotAllowed.code(), Some(2064));
        }

        #[test]
        fn empty_key_is_invalid() {
            let mut collection = VfpCollection::new();
            assert_eq!(
                collection.add(1, Some("".into()), None, None),
                Err(OopError::InvalidArgument)
            );
            assert_eq!(collection.count(), 0);
        }

        #[test]
        fn duplicate_key_leaves_existing_item_intact() {
            let mut collection = keyed();
            assert_eq!(
                collection.add(95, Some("b".into()), None, None),
                Err(OopError::DuplicateKey)
            );
            assert_eq!(OopError::DuplicateKey.code(), Some(2062));
            assert_eq!(collection.item(Key("b")), Ok(&20));
        }

        #[test]
        fn removing_by_key_shifts_indices_and_allows_reusing_the_key() {
            let mut collection = keyed();
            collection.remove(Key("b")).unwrap();
            assert_eq!(collection.item(Index(1)), Ok(&10));
            collection.add(40, Some("b".into()), None, None).unwrap();
            assert_eq!(collection.get_key(Key("b")), GetKeyResult::Index(3));
        }

        #[test]
        fn removing_by_index_uses_positional_order() {
            let mut collection = keyed();
            collection.key_sort = KeySort::KeyAsc;
            collection.remove(Index(1)).unwrap();
            assert_eq!(
                collection.item(Key("b")),
                Err(OopError::CollectionItemNotFound)
            );
            assert_eq!(collection.count(), 2);
        }

        #[test]
        fn removing_unknown_items_is_an_error() {
            let mut collection = keyed();
            for selector in [Index(0), Index(4), Key("B")] {
                assert_eq!(
                    collection.remove(selector),
                    Err(OopError::CollectionItemNotFound)
                );
            }
            assert_eq!(collection.count(), 3);
        }

        #[test]
        fn negative_one_clears_the_collection() {
            let mut collection = keyed();
            collection.remove(Index(-1)).unwrap();
            assert_eq!(collection.count(), 0);
            collection.add(42, None, None, None).unwrap();
            assert_eq!(collection.item(Index(1)), Ok(&42));
        }

        #[test]
        fn all_key_sort_orders_leave_item_positions_unchanged() {
            let mut collection = keyed();
            for (raw, expected) in [
                (0, [20, 10, 30]),
                (1, [30, 10, 20]),
                (2, [10, 20, 30]),
                (3, [30, 20, 10]),
            ] {
                collection.key_sort = KeySort::try_from(raw).unwrap();
                assert!(collection.iter().copied().eq(expected));
                assert_eq!(collection.get_key(Key("b")), GetKeyResult::Index(1));
            }
            assert_eq!(KeySort::try_from(4), Err(OopError::InvalidArgument));
        }

        #[test]
        fn unkeyed_key_sort_uses_index_direction() {
            let mut collection = VfpCollection::new();
            collection.add(10, None, None, None).unwrap();
            collection.add(20, None, None, None).unwrap();
            collection.key_sort = KeySort::KeyAsc;
            assert!(collection.iter().copied().eq([10, 20]));
            collection.key_sort = KeySort::KeyDesc;
            assert!(collection.iter().copied().eq([20, 10]));
        }

        #[test]
        fn append_uses_last_index_even_with_key_sort_enabled() {
            let mut collection = keyed();
            collection.key_sort = KeySort::KeyAsc;
            collection.add(1, Some("A".into()), None, None).unwrap();
            assert_eq!(collection.item(Index(4)), Ok(&1));
            assert_eq!(collection.iter().next(), Some(&1));
        }

        #[test]
        fn vfp_values_of_different_types_can_share_a_collection() {
            let object = DynamicObject::empty();
            let mut collection = VfpCollection::new();
            collection.add(VfpValue::Null, None, None, None).unwrap();
            collection
                .add(object.id().into(), None, None, None)
                .unwrap();
            collection.add("title".into(), None, None, None).unwrap();
            assert_eq!(collection.item(Index(1)), Ok(&VfpValue::Null));
            assert_eq!(
                collection.item(Index(2)),
                Ok(&VfpValue::Object(object.id()))
            );
            assert_eq!(collection.item(Index(3)), Ok(&VfpValue::from("title")));
        }
    }

    fn registered_object(members: Vec<Member>) -> DynamicObject {
        let mut registry = ClassRegistry::new();
        let mut class = ClassDefinition::new("TestObject", "Custom");
        class.members = members;
        registry.register(class).unwrap();
        registry.create_object("TestObject").unwrap()
    }

    fn property_array<'a>(object: &'a DynamicObject, name: &str) -> &'a PropertyArray {
        let PropertyValue::Array(array) = object.property(name).unwrap() else {
            panic!("expected an array property");
        };
        array
    }

    mod properties {
        use super::*;
        use arrays::{ArrayValue, alen};

        #[test]
        fn empty_exposes_no_intrinsic_members() {
            let object = DynamicObject::empty();
            for flag in 0..=2 {
                assert_eq!(object.amembers(flag), Ok(None));
            }
            assert_eq!(
                object.pem_status("BaseClass", 5),
                Ok(PemStatus::Logical(false))
            );
        }

        #[test]
        fn omitted_initial_value_defaults_to_false() {
            let mut object = DynamicObject::empty();
            assert_eq!(object.add_property("Ready", None), Ok(true));
            assert_eq!(object.property("ready"), Ok(&PropertyValue::Scalar(FALSE)));
        }

        #[test]
        fn omitted_value_leaves_existing_scalar_unchanged() {
            let mut object = DynamicObject::empty();
            object.add_property("Title", Some("draft".into())).unwrap();
            assert_eq!(object.add_property("TITLE", None), Ok(true));
            assert_eq!(
                object.property("title"),
                Ok(&PropertyValue::Scalar("draft".into()))
            );
        }

        #[test]
        fn addproperty_updates_existing_scalar_case_insensitively() {
            let mut object = DynamicObject::empty();
            object.add_property("Title", Some("draft".into())).unwrap();
            object.add_property("TITLE", Some("final".into())).unwrap();
            assert_eq!(
                object.property("title"),
                Ok(&PropertyValue::Scalar("final".into()))
            );
            let members = object.amembers(0).unwrap().unwrap();
            assert_eq!(alen(&members, None), Ok(1));
            assert_eq!(members.get_1d(1), Ok(&ArrayValue::from("Title")));
        }

        #[test]
        fn null_is_a_provided_value() {
            let mut object = DynamicObject::empty();
            object.add_property("Value", Some(VfpValue::Null)).unwrap();
            assert_eq!(
                object.property("value"),
                Ok(&PropertyValue::Scalar(VfpValue::Null))
            );
        }

        #[test]
        fn arrays_initialize_every_cell() {
            let mut object = DynamicObject::empty();
            object
                .add_property("Entries (2, 3)", Some(7.into()))
                .unwrap();
            let array = property_array(&object, "ENTRIES");
            assert_eq!(array.dimensions(), (2, Some(3)));
            assert!((1..=6).all(|index| array.get(index, None) == Ok(&7.into())));
        }

        #[test]
        fn brackets_create_one_dimensional_arrays() {
            let mut object = DynamicObject::empty();
            assert_eq!(object.add_property("Entries[2]", None), Ok(true));
            let array = property_array(&object, "Entries");
            assert_eq!(array.dimensions(), (2, None));
            assert_eq!(array.get(2, None), Ok(&FALSE));
            assert_eq!(array.get(1, Some(1)), Err(OopError::ArraySubscript));
        }

        #[test]
        fn array_subscripts_are_one_based_and_row_major() {
            let mut object = DynamicObject::empty();
            object.add_property("Cells(2,2)", None).unwrap();
            object
                .set_array_element("Cells", 2, Some(1), 25.into())
                .unwrap();
            let array = property_array(&object, "Cells");
            assert_eq!(array.get(3, None), Ok(&25.into()));
            for (row, column) in [
                (0, None),
                (5, None),
                (1, Some(0)),
                (3, Some(1)),
                (1, Some(3)),
            ] {
                assert_eq!(array.get(row, column), Err(OopError::ArraySubscript));
            }
        }

        #[test]
        fn arrays_can_store_object_references() {
            let mut object = DynamicObject::empty();
            let child = DynamicObject::empty();
            object
                .add_property("Items[1]", Some(child.id().into()))
                .unwrap();
            assert_eq!(
                property_array(&object, "Items").get(1, None),
                Ok(&child.id().into())
            );
        }

        #[test]
        fn specifying_dimensions_redimensions_and_reinitializes_array() {
            let mut object = DynamicObject::empty();
            object.add_property("Items(2)", Some(10.into())).unwrap();
            object.add_property("items[1,3]", Some(20.into())).unwrap();
            let array = property_array(&object, "Items");
            assert_eq!(array.dimensions(), (1, Some(3)));
            assert!((1..=3).all(|index| array.get(index, None) == Ok(&20.into())));
        }

        #[test]
        fn no_dimensions_refills_existing_array_without_reshaping() {
            let mut object = DynamicObject::empty();
            object.add_property("Items[2,2]", Some(10.into())).unwrap();
            object.add_property("ITEMS", None).unwrap();
            let array = property_array(&object, "Items");
            assert_eq!(array.dimensions(), (2, Some(2)));
            assert!((1..=4).all(|index| array.get(index, None) == Ok(&FALSE)));
        }

        #[test]
        fn array_declaration_does_not_convert_an_existing_scalar() {
            let mut object = DynamicObject::empty();
            object.add_property("Value", Some(10.into())).unwrap();
            assert_eq!(object.add_property("Value(2)", Some(20.into())), Ok(false));
            assert_eq!(
                object.property("Value"),
                Ok(&PropertyValue::Scalar(10.into()))
            );
        }

        #[test]
        fn failed_array_redimension_preserves_old_shape_and_values() {
            let mut object = DynamicObject::empty();
            object.add_property("Items[2]", Some(10.into())).unwrap();
            assert_eq!(
                object.add_property("Items[0]", None),
                Err(OopError::InvalidArrayDimensions)
            );
            let array = property_array(&object, "Items");
            assert_eq!(array.dimensions(), (2, None));
            assert_eq!(array.get(2, None), Ok(&10.into()));
        }

        #[test]
        fn invalid_property_names_fail_without_adding_members() {
            let mut object = DynamicObject::empty();
            for name in ["", "two names", "3rd", "a.b", "x[2)", "x[]more"] {
                assert_eq!(
                    object.add_property(name, None),
                    Err(OopError::InvalidPropertyName)
                );
            }
            assert_eq!(object.amembers(1), Ok(None));
        }

        #[test]
        fn invalid_dimensions_and_overflow_are_rejected() {
            let mut object = DynamicObject::empty();
            for declaration in ["x[2,0]", "x[-1]", "x[2,3,4]", "x[]", "x[one]"] {
                assert_eq!(
                    object.add_property(declaration, None),
                    Err(OopError::InvalidArrayDimensions)
                );
            }
            assert_eq!(
                PropertyArray::new(usize::MAX, Some(2), FALSE),
                Err(OopError::InvalidArrayDimensions)
            );
        }

        #[test]
        fn public_dynamic_properties_can_be_removed_case_insensitively() {
            let mut object = registered_object(vec![]);
            object.add_property("Ready", None).unwrap();
            assert!(object.remove_property("READY"));
            assert!(!object.remove_property("ready"));
            assert_eq!(object.pem_status("ready", 5), Ok(PemStatus::Logical(false)));
        }

        #[test]
        fn array_removal_requires_the_whole_property_name() {
            let mut object = DynamicObject::empty();
            object.add_property("items[2]", None).unwrap();
            assert!(!object.remove_property("items[1]"));
            assert_eq!(property_array(&object, "items").dimensions(), (2, None));
            assert!(object.remove_property("items"));
        }

        #[test]
        fn class_members_are_not_removable() {
            let mut object = registered_object(vec![
                Member::property("Color", "red"),
                Member::method("Paint"),
            ]);
            assert!(!object.remove_property("Color"));
            assert!(!object.remove_property("Paint"));
            assert_eq!(
                object.property("Color"),
                Ok(&PropertyValue::Scalar("red".into()))
            );
        }

        #[test]
        fn protected_and_hidden_properties_reject_public_writes() {
            let mut object = registered_object(vec![
                Member::property("ProtectedValue", 1).with_visibility(Visibility::Protected),
                Member::property("HiddenValue", 2).with_visibility(Visibility::Hidden),
            ]);
            for member in ["ProtectedValue", "HiddenValue"] {
                assert_eq!(
                    object.add_property(member, Some(3.into())),
                    Err(OopError::PropertyNotFound)
                );
                assert_eq!(
                    object.set_property(member, 3.into()),
                    Err(OopError::PropertyNotFound)
                );
                assert_eq!(object.property(member), Err(OopError::PropertyNotFound));
            }
            assert_eq!(
                object.pem_status("HiddenValue", 5),
                Ok(PemStatus::Logical(true))
            );
        }

        #[test]
        fn restricted_addproperty_method_prevents_dynamic_addition() {
            let mut object = registered_object(vec![
                Member::method("AddProperty").with_visibility(Visibility::Protected),
            ]);
            assert_eq!(object.add_property("DynamicProp", None), Ok(false));
            assert_eq!(
                object.pem_status("DynamicProp", 5),
                Ok(PemStatus::Logical(false))
            );
        }

        #[test]
        fn read_only_property_rejects_addproperty_and_assignment() {
            let mut object = registered_object(vec![]);
            assert_eq!(
                object.add_property("BaseClass", None),
                Err(OopError::ReadOnlyProperty)
            );
            assert_eq!(
                object.set_property("BaseClass", "Empty".into()),
                Err(OopError::ReadOnlyProperty)
            );
            assert_eq!(
                object.pem_status("baseclass", 1),
                Ok(PemStatus::Logical(true))
            );
        }

        #[test]
        fn pemstatus_tracks_scalar_values_relative_to_defaults() {
            let mut object = registered_object(vec![Member::property("Enabled", false)]);
            assert_eq!(
                object.pem_status("Enabled", 0),
                Ok(PemStatus::Logical(false))
            );
            object.set_property("Enabled", true.into()).unwrap();
            assert_eq!(
                object.pem_status("Enabled", 0),
                Ok(PemStatus::Logical(true))
            );
            object.set_property("Enabled", false.into()).unwrap();
            assert_eq!(
                object.pem_status("Enabled", 0),
                Ok(PemStatus::Logical(false))
            );
        }

        #[test]
        fn pemstatus_does_not_report_array_element_changes() {
            let mut object = DynamicObject::empty();
            object.add_property("Items[2]", None).unwrap();
            object
                .set_array_element("items", 1, None, 5.into())
                .unwrap();
            assert_eq!(object.pem_status("items", 0), Ok(PemStatus::Logical(false)));
        }

        #[test]
        fn pemstatus_reports_exact_type_labels() {
            let object = registered_object(vec![
                Member::property("Caption", "test"),
                Member::event("Click"),
                Member::method("Paint"),
                Member::child_object("Button1"),
            ]);
            for (name, label) in [
                ("Caption", "Property"),
                ("Click", "Event"),
                ("Paint", "Method"),
                ("Button1", "Object"),
            ] {
                assert_eq!(object.pem_status(name, 3).unwrap().type_name(), Some(label));
            }
        }

        #[test]
        fn pemstatus_distinguishes_user_members_and_protected_visibility() {
            let object = registered_object(vec![
                Member::method("Helper").with_visibility(Visibility::Protected),
                Member::method("Secret").with_visibility(Visibility::Hidden),
            ]);
            assert_eq!(object.pem_status("Helper", 2), Ok(PemStatus::Logical(true)));
            assert_eq!(
                object.pem_status("Secret", 2),
                Ok(PemStatus::Logical(false))
            );
            assert_eq!(object.pem_status("Helper", 4), Ok(PemStatus::Logical(true)));
            assert_eq!(object.pem_status("Init", 4), Ok(PemStatus::Logical(false)));
        }

        #[test]
        fn pemstatus_missing_member_and_attribute_are_distinct() {
            let object = DynamicObject::empty();
            assert_eq!(
                object.pem_status("Absent", 5),
                Ok(PemStatus::Logical(false))
            );
            assert_eq!(
                object.pem_status("Absent", 3),
                Err(OopError::PropertyNotFound)
            );
            assert_eq!(
                object.pem_status("Absent", 7),
                Err(OopError::InvalidArgument)
            );
        }

        #[test]
        fn amembers_property_layout_is_one_dimensional() {
            let mut object = DynamicObject::empty();
            object.add_property("Beta", None).unwrap();
            object.add_property("alpha", None).unwrap();
            let array = object.amembers(0).unwrap().unwrap();
            assert_eq!(alen(&array, Some(1)), Ok(2));
            assert_eq!(alen(&array, Some(2)), Ok(0));
            assert_eq!(array.get_1d(1), Ok(&"alpha".into()));
            assert_eq!(array.get_1d(2), Ok(&"Beta".into()));
        }

        #[test]
        fn amembers_typed_layout_pairs_members_with_labels() {
            let object = registered_object(vec![
                Member::event("AEvent"),
                Member::child_object("AChild"),
            ]);
            let array = object.amembers(1).unwrap().unwrap();
            assert_eq!(alen(&array, Some(2)), Ok(2));
            assert_eq!(array.get_2d(1, 1), Ok(&"AChild".into()));
            assert_eq!(array.get_2d(1, 2), Ok(&"Object".into()));
            let event_row = (1..=alen(&array, Some(1)).unwrap())
                .find(|&row| array.get_2d(row, 1) == Ok(&"AEvent".into()))
                .unwrap();
            assert_eq!(array.get_2d(event_row, 2), Ok(&"Event".into()));
        }

        #[test]
        fn child_object_enumeration_excludes_object_valued_properties() {
            let child = DynamicObject::empty();
            let object = registered_object(vec![
                Member::child_object("Button1"),
                Member::property("Reference", child.id()),
            ]);
            let array = object.amembers(2).unwrap().unwrap();
            assert_eq!(alen(&array, None), Ok(1));
            assert_eq!(array.get_1d(1), Ok(&"Button1".into()));
            assert_eq!(object.amembers(3), Err(ArrayError::InvalidArgument));
        }
    }

    mod exception {
        use super::*;

        #[test]
        fn exception_exposes_all_eight_error_fields_by_name() {
            let payload = DynamicObject::empty();
            let exception = VfpException {
                error_no: 2071,
                message: "A user exception".into(),
                procedure: "run".into(),
                line_no: 6,
                line_contents: "THROW payload".into(),
                details: Some("extra context".into()),
                stack_level: 2,
                user_value: payload.id().into(),
            };
            for (name, value) in [
                ("ERRORNO", 2071.into()),
                ("MESSAGE", "A user exception".into()),
                ("PROCEDURE", "run".into()),
                ("LINENO", 6.into()),
                ("LINECONTENTS", "THROW payload".into()),
                ("DETAILS", "extra context".into()),
                ("STACKLEVEL", 2.into()),
                ("USERVALUE", payload.id().into()),
            ] {
                assert_eq!(exception.property(name), Some(value));
            }
            assert_eq!(exception.property("Missing"), None);
        }

        #[test]
        fn absent_exception_details_are_null() {
            let exception = VfpException::default();
            assert_eq!(exception.property("Details"), Some(VfpValue::Null));
            assert_eq!(exception.property("ErrorNo"), Some(0.into()));
        }

        #[test]
        fn exception_subclass_inherits_error_properties() {
            let mut registry = ClassRegistry::new();
            registry
                .register(ClassDefinition::new("CustomError", "Exception"))
                .unwrap();
            let mut object = registry.create_object("CustomError").unwrap();
            assert_eq!(object.class_metadata().base_class, "Exception");
            assert_eq!(
                object.pem_status("UserValue", 6),
                Ok(PemStatus::Logical(true))
            );
            object.set_property("ErrorNo", 1098.into()).unwrap();
            assert_eq!(
                object.property("errorno"),
                Ok(&PropertyValue::Scalar(1098.into()))
            );
        }
    }

    mod classes {
        use super::*;

        fn hierarchy() -> ClassRegistry {
            let mut registry = ClassRegistry::new();
            let mut root = ClassDefinition::new("Root", "Custom");
            root.class_library = "classes.prg".into();
            root.members = vec![
                Member::property("RootOnly", 1),
                Member::property("Caption", "root"),
                Member::method("Refresh"),
            ];
            registry.register(root).unwrap();
            let mut middle = ClassDefinition::new("Middle", "Root");
            middle.members = vec![Member::property("MiddleOnly", 2)];
            registry.register(middle).unwrap();
            let mut leaf = ClassDefinition::new("Leaf", "Middle");
            leaf.class_library = "widgets.vcx".into();
            leaf.members = vec![
                Member::property("Caption", "leaf"),
                Member::method("Refresh"),
            ];
            registry.register(leaf).unwrap();
            registry
        }

        #[test]
        fn empty_is_a_known_base_class_and_has_no_class_property() {
            let registry = ClassRegistry::new();
            let object = registry.create_object("empty").unwrap();
            assert_eq!(object.class_metadata().base_class, "Empty");
            assert_eq!(object.property("Class"), Err(OopError::PropertyNotFound));
        }

        #[test]
        fn collection_has_native_count_keysort_and_item_members() {
            let registry = ClassRegistry::new();
            let object = registry.create_object("COLLECTION").unwrap();
            assert_eq!(
                object.property("Count"),
                Ok(&PropertyValue::Scalar(0.into()))
            );
            assert_eq!(
                object.property("KeySort"),
                Ok(&PropertyValue::Scalar(0.into()))
            );
            assert_eq!(object.pem_status("Count", 1), Ok(PemStatus::Logical(true)));
            let target = registry
                .resolve_method("Collection", None, "Item")
                .unwrap()
                .unwrap();
            assert_eq!(target.class, "Collection");
            assert_eq!(target.kind, MemberKind::Method);
        }

        #[test]
        fn class_metadata_names_immediate_parent_and_ultimate_base() {
            let object = hierarchy().create_object("lEaF").unwrap();
            assert_eq!(
                object.class_metadata(),
                &ClassMetadata {
                    class: "Leaf".into(),
                    parent_class: "Middle".into(),
                    base_class: "Custom".into(),
                    class_library: "widgets.vcx".into(),
                }
            );
            assert_eq!(
                object.property("ParentClass"),
                Ok(&PropertyValue::Scalar("Middle".into()))
            );
            assert_eq!(
                object.property("ClassLibrary"),
                Ok(&PropertyValue::Scalar("widgets.vcx".into()))
            );
        }

        #[test]
        fn instantiation_merges_properties_and_applies_child_overrides() {
            let object = hierarchy().create_object("Leaf").unwrap();
            assert_eq!(
                object.property("RootOnly"),
                Ok(&PropertyValue::Scalar(1.into()))
            );
            assert_eq!(
                object.property("MiddleOnly"),
                Ok(&PropertyValue::Scalar(2.into()))
            );
            assert_eq!(
                object.property("cAPTION"),
                Ok(&PropertyValue::Scalar("leaf".into()))
            );
            assert_eq!(
                object.pem_status("MiddleOnly", 6),
                Ok(PemStatus::Logical(true))
            );
            assert_eq!(
                object.pem_status("Caption", 6),
                Ok(PemStatus::Logical(false))
            );
        }

        #[test]
        fn instances_have_independent_defaults_ids_and_dynamic_members() {
            let registry = hierarchy();
            let mut first = registry.create_object("Leaf").unwrap();
            let second = registry.create_object("Leaf").unwrap();
            first.set_property("RootOnly", 99.into()).unwrap();
            first.add_property("NewValue", None).unwrap();
            assert_ne!(first.id(), second.id());
            assert_eq!(
                second.property("RootOnly"),
                Ok(&PropertyValue::Scalar(1.into()))
            );
            assert_eq!(second.property("NewValue"), Err(OopError::PropertyNotFound));
        }

        #[test]
        fn explicit_libraries_disambiguate_names_and_normalize_windows_paths() {
            let mut registry = ClassRegistry::new();
            for library in ["ALib\\Widgets.vcx", "b/widgets.vcx"] {
                let mut class = ClassDefinition::new("Widget", "Custom");
                class.class_library = library.into();
                registry.register(class).unwrap();
            }
            let first = registry.new_object("WIDGET", "alib/widgets.VCX").unwrap();
            assert_eq!(first.class_metadata().class_library, "ALib\\Widgets.vcx");
            let selected = registry.create_object("widget").unwrap();
            assert_eq!(selected.class_metadata().class_library, "b/widgets.vcx");
            assert_eq!(
                registry.new_object("Widget", "wrong.vcx").unwrap_err(),
                OopError::ClassNotFound
            );
        }

        #[test]
        fn unqualified_parent_prefers_its_own_library() {
            let mut registry = ClassRegistry::new();
            for (library, value) in [("a.prg", 1), ("b.prg", 2)] {
                let mut parent = ClassDefinition::new("ParentWidget", "Custom");
                parent.class_library = library.into();
                parent.members.push(Member::property("Origin", value));
                registry.register(parent).unwrap();
            }
            let mut child = ClassDefinition::new("ChildWidget", "ParentWidget");
            child.class_library = "a.prg".into();
            registry.register(child).unwrap();
            let object = registry.create_object("ChildWidget").unwrap();
            assert_eq!(
                object.property("Origin"),
                Ok(&PropertyValue::Scalar(1.into()))
            );
        }

        #[test]
        fn explicitly_qualified_parent_stays_bound_after_new_registration() {
            let mut registry = ClassRegistry::new();
            let mut parent = ClassDefinition::new("Root", "Custom");
            parent.class_library = "original.prg".into();
            parent.members.push(Member::property("Value", 1));
            registry.register(parent).unwrap();
            let mut child = ClassDefinition::new("Child", "Root");
            child.parent_library = Some("ORIGINAL.PRG".into());
            registry.register(child).unwrap();
            let mut other = ClassDefinition::new("Root", "Collection");
            other.class_library = "other.prg".into();
            other.members.push(Member::property("Value", 2));
            registry.register(other).unwrap();
            let object = registry.create_object("Child").unwrap();
            assert_eq!(object.class_metadata().base_class, "Custom");
            assert_eq!(
                object.property("Value"),
                Ok(&PropertyValue::Scalar(1.into()))
            );
        }

        #[test]
        fn dispatch_and_dodefault_skip_classes_without_implementations() {
            let registry = hierarchy();
            let chain = registry.method_chain("Leaf", None, "refresh").unwrap();
            assert!(
                chain
                    .iter()
                    .map(|target| target.class.as_str())
                    .eq(["Leaf", "Root"])
            );
            assert_eq!(
                registry.resolve_method("Leaf", None, "Refresh"),
                Ok(Some(chain[0].clone()))
            );
            assert_eq!(registry.do_default(&chain[0]), Ok(Some(chain[1].clone())));
            assert_eq!(registry.do_default(&chain[1]), Ok(None));
        }

        #[test]
        fn dodefault_also_resolves_native_event_implementations() {
            let mut registry = ClassRegistry::new();
            let mut class = ClassDefinition::new("Widget", "Custom");
            class.members.push(Member::method("INIT"));
            registry.register(class).unwrap();
            let own = registry
                .resolve_method("Widget", None, "Init")
                .unwrap()
                .unwrap();
            assert_eq!(own.kind, MemberKind::Event);
            let base = registry.do_default(&own).unwrap().unwrap();
            assert_eq!(base.class, "Custom");
            assert_eq!(base.member, "Init");
            assert_eq!(base.kind, MemberKind::Event);
        }

        #[test]
        fn subclass_keeps_an_explicit_name_default() {
            let mut registry = ClassRegistry::new();
            let mut class = ClassDefinition::new("Widget", "Custom");
            class.members.push(Member::property("Name", "NamedWidget"));
            registry.register(class).unwrap();
            registry
                .register(ClassDefinition::new("Child", "Widget"))
                .unwrap();
            let object = registry.create_object("Child").unwrap();
            assert_eq!(
                object.property("Name"),
                Ok(&PropertyValue::Scalar("NamedWidget".into()))
            );
        }

        #[test]
        fn class_cannot_redefine_read_only_metadata() {
            let mut registry = ClassRegistry::new();
            let mut class = ClassDefinition::new("Widget", "Custom");
            class.members.push(Member::property("Class", "wrong"));
            assert_eq!(registry.register(class), Err(OopError::ReadOnlyProperty));
        }

        #[test]
        fn protected_lists_restrict_inherited_members() {
            let mut registry = hierarchy();
            let mut child = ClassDefinition::new("Restricted", "Leaf");
            child.protected = vec!["rOoToNlY".into(), "refresh".into()];
            registry.register(child).unwrap();
            let object = registry.create_object("Restricted").unwrap();
            assert_eq!(object.property("RootOnly"), Err(OopError::PropertyNotFound));
            assert_eq!(
                object.pem_status("RootOnly", 2),
                Ok(PemStatus::Logical(true))
            );
            assert_eq!(
                object.pem_status("RootOnly", 6),
                Ok(PemStatus::Logical(true))
            );
            assert_eq!(
                registry.resolve_method("Restricted", None, "Refresh"),
                Err(OopError::MemberNotPublic)
            );
        }

        #[test]
        fn hidden_lists_restrict_public_dispatch_and_native_pem_visibility() {
            let mut registry = hierarchy();
            let mut child = ClassDefinition::new("Restricted", "Leaf");
            child.hidden = vec!["Refresh".into(), "Tag".into()];
            registry.register(child).unwrap();
            let object = registry.create_object("Restricted").unwrap();
            assert_eq!(object.pem_status("Tag", 5), Ok(PemStatus::Logical(false)));
            assert_eq!(
                object.pem_status("Refresh", 5),
                Ok(PemStatus::Logical(true))
            );
            assert_eq!(
                registry.resolve_method("Restricted", None, "Refresh"),
                Err(OopError::MemberNotPublic)
            );
        }

        #[test]
        fn dodefault_can_use_protected_parent_methods() {
            let mut registry = ClassRegistry::new();
            let mut parent = ClassDefinition::new("Parent", "Custom");
            parent
                .members
                .push(Member::method("Compute").with_visibility(Visibility::Protected));
            registry.register(parent).unwrap();
            let mut child = ClassDefinition::new("Child", "Parent");
            child.members.push(Member::method("Compute"));
            registry.register(child).unwrap();
            let current = registry
                .resolve_method("Child", None, "Compute")
                .unwrap()
                .unwrap();
            let default = registry.do_default(&current).unwrap().unwrap();
            assert_eq!(default.class, "Parent");
            assert_eq!(default.visibility, Visibility::Protected);
        }

        #[test]
        fn dodefault_skips_hidden_ancestor_implementations() {
            let mut registry = hierarchy();
            let mut parent = ClassDefinition::new("PrivateOverride", "Root");
            parent
                .members
                .push(Member::method("Refresh").with_visibility(Visibility::Hidden));
            registry.register(parent).unwrap();
            let mut leaf = ClassDefinition::new("PublicOverride", "PrivateOverride");
            leaf.members.push(Member::method("Refresh"));
            registry.register(leaf).unwrap();
            let current = registry
                .resolve_method("PublicOverride", None, "Refresh")
                .unwrap()
                .unwrap();
            assert_eq!(
                registry.do_default(&current).unwrap().unwrap().class,
                "Root"
            );
        }

        #[test]
        fn missing_class_method_or_invalid_default_target_is_reported() {
            let registry = hierarchy();
            assert_eq!(
                registry.method_chain("Absent", None, "Refresh"),
                Err(OopError::ClassNotFound)
            );
            assert_eq!(registry.resolve_method("Leaf", None, "Caption"), Ok(None));
            assert_eq!(registry.resolve_method("Leaf", None, "Absent"), Ok(None));
            let mut target = registry
                .resolve_method("Leaf", None, "Refresh")
                .unwrap()
                .unwrap();
            target.member = "RootOnly".into();
            assert_eq!(
                registry.do_default(&target),
                Err(OopError::InvalidDefaultTarget)
            );
        }

        #[test]
        fn rejects_missing_parents_and_empty_subclasses() {
            let mut registry = ClassRegistry::new();
            assert_eq!(
                registry.register(ClassDefinition::new("Unresolved", "Unknown")),
                Err(OopError::ClassNotFound)
            );
            assert_eq!(
                registry.register(ClassDefinition::new("ShouldFail", "eMpTy")),
                Err(OopError::EmptyCannotBeSubclassed)
            );
            assert_eq!(
                registry.create_object("Unresolved").unwrap_err(),
                OopError::ClassNotFound
            );
        }

        #[test]
        fn rejects_duplicate_classes_and_members_case_insensitively() {
            let mut registry = hierarchy();
            let mut duplicate = ClassDefinition::new("ROOT", "Custom");
            duplicate.class_library = "CLASSES.PRG".into();
            assert_eq!(registry.register(duplicate), Err(OopError::DuplicateClass));
            let mut class = ClassDefinition::new("NewWidget", "Custom");
            class.members = vec![Member::method("Paint"), Member::property("paint", 0)];
            assert_eq!(registry.register(class), Err(OopError::DuplicateMember));
        }

        #[test]
        fn rejects_invalid_class_names_and_visibility_lists() {
            let mut registry = ClassRegistry::new();
            assert_eq!(
                registry.register(ClassDefinition::new("bad class", "Custom")),
                Err(OopError::InvalidClassName)
            );
            let mut class = ClassDefinition::new("Widget", "Custom");
            class.hidden.push("Missing".into());
            assert_eq!(
                registry.register(class.clone()),
                Err(OopError::PropertyNotFound)
            );
            class.members.push(Member::method("Missing"));
            class.protected.push("missing".into());
            assert_eq!(registry.register(class), Err(OopError::InvalidArgument));
        }
    }

    mod events {
        use super::*;
        use EventTrigger::{MethodCall, RaiseEvent, System};
        use InvocationKind::{AfterDelegate, AssignProperty, BeforeDelegate, Native};

        fn source() -> DynamicObject {
            registered_object(vec![
                Member::event("Click"),
                Member::event("Change"),
                Member::method("Refresh"),
                Member::property("Caption", "old"),
                Member::method("PrivateCall").with_visibility(Visibility::Protected),
            ])
        }

        fn handler() -> DynamicObject {
            registered_object(vec![
                Member::method("Handle"),
                Member::method("Log"),
                Member::event("OnEvent"),
                Member::method("HiddenMethod").with_visibility(Visibility::Hidden),
            ])
        }

        fn calls(plan: &[EventInvocation]) -> Vec<(InvocationKind, ObjectId, &str)> {
            plan.iter()
                .map(|call| (call.kind, call.target, call.member.as_str()))
                .collect()
        }

        #[test]
        fn unbound_raise_contains_the_native_invocation_and_arguments() {
            let binder = EventBinder::new();
            let source = source();
            let arguments = [12.into(), true.into()];
            let plan = binder.raise_event(&source, "cLiCk", &arguments).unwrap();
            assert_eq!(calls(&plan), [(Native, source.id(), "Click")]);
            assert_eq!(&*plan[0].arguments, &arguments);
        }

        #[test]
        fn bind_returns_count_for_the_specific_source_event() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Handle", None),
                Ok(1)
            );
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Log", None),
                Ok(2)
            );
            assert_eq!(
                binder.bind_event(&source, "Change", &handler, "Log", None),
                Ok(1)
            );
        }

        #[test]
        fn before_and_after_delegates_each_run_fifo() {
            let binder = EventBinder::new();
            let source = source();
            let first = handler();
            let second = handler();
            for (handler, delegate, flags) in [
                (&first, "Handle", 1),
                (&first, "Log", 0),
                (&second, "Handle", 0),
                (&second, "Log", 1),
            ] {
                binder
                    .bind_event(&source, "Click", handler, delegate, Some(flags))
                    .unwrap();
            }
            let plan = binder.raise_event(&source, "Click", &[9.into()]).unwrap();
            assert_eq!(
                calls(&plan),
                [
                    (BeforeDelegate, first.id(), "Log"),
                    (BeforeDelegate, second.id(), "Handle"),
                    (Native, source.id(), "Click"),
                    (AfterDelegate, first.id(), "Handle"),
                    (AfterDelegate, second.id(), "Log"),
                ]
            );
            assert!(
                plan.iter()
                    .all(|call| call.arguments.as_ref() == [9.into()])
            );
        }

        #[test]
        fn duplicate_case_insensitive_bind_is_idempotent() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "click", &handler, "HANDLE", None),
                Ok(1)
            );
            assert_eq!(
                binder.bind_event(&source, "CLICK", &handler, "handle", Some(0)),
                Ok(1)
            );
            assert_eq!(binder.aevents(&source, None).len(), 1);
        }

        #[test]
        fn rebinding_flags_keeps_registration_order() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "Click", &handler, "Handle", None)
                .unwrap();
            binder
                .bind_event(&source, "Click", &handler, "Log", Some(1))
                .unwrap();
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Handle", Some(1)),
                Ok(2)
            );
            let plan = binder.raise_event(&source, "Click", &[]).unwrap();
            assert_eq!(
                calls(&plan),
                [
                    (Native, source.id(), "Click"),
                    (AfterDelegate, handler.id(), "Handle"),
                    (AfterDelegate, handler.id(), "Log"),
                ]
            );
        }

        #[test]
        fn accepts_only_the_defined_additive_flag_bits() {
            for flags in 0..=7 {
                assert_eq!(EventFlags::try_from(flags).unwrap().bits(), flags);
            }
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Handle", Some(8)),
                Err(OopError::InvalidArgument)
            );
            assert!(binder.aevents(&source, None).is_empty());
        }

        #[test]
        fn method_call_flag_filters_both_system_and_explicit_triggers() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "Refresh", &handler, "Handle", Some(2))
                .unwrap();
            for trigger in [System, RaiseEvent, MethodCall] {
                let plan = binder.event_plan(&source, "Refresh", &[], trigger).unwrap();
                let kinds: Vec<_> = plan.iter().map(|invocation| invocation.kind).collect();
                if trigger == MethodCall {
                    assert_eq!(kinds, [BeforeDelegate, Native]);
                } else {
                    assert_eq!(kinds, [Native]);
                }
            }
        }

        #[test]
        fn flags_can_combine_after_method_call_and_recursion_policy() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "Refresh", &handler, "Handle", Some(7))
                .unwrap();
            binder
                .dispatch_event(&source, "Refresh", &[], MethodCall, |plan| {
                    assert_eq!(
                        calls(plan),
                        [
                            (Native, source.id(), "Refresh"),
                            (AfterDelegate, handler.id(), "Handle"),
                        ]
                    );
                    let nested = binder
                        .event_plan(&source, "Refresh", &[], MethodCall)
                        .unwrap();
                    assert_eq!(calls(&nested), [(Native, source.id(), "Refresh")]);
                })
                .unwrap();
        }

        #[test]
        fn recursion_flag_only_skips_the_guarded_delegate() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "Click", &handler, "Handle", Some(4))
                .unwrap();
            binder
                .bind_event(&source, "Click", &handler, "Log", None)
                .unwrap();
            binder
                .dispatch_event(&source, "Click", &[], System, |_| {
                    let nested = binder
                        .event_plan(&source, "CLICK", &[], MethodCall)
                        .unwrap();
                    assert_eq!(
                        calls(&nested),
                        [
                            (BeforeDelegate, handler.id(), "Log"),
                            (Native, source.id(), "Click"),
                        ]
                    );
                })
                .unwrap();
            assert_eq!(
                binder
                    .event_plan(&source, "Click", &[], System)
                    .unwrap()
                    .len(),
                3
            );
        }

        #[test]
        fn recursive_raise_of_the_same_object_event_is_ignored() {
            let binder = EventBinder::new();
            let source = source();
            let ran = binder
                .dispatch_event(&source, "Click", &[], RaiseEvent, |_| {
                    assert!(
                        binder
                            .raise_event(&source, "CLICK", &[])
                            .unwrap()
                            .is_empty()
                    );
                    let nested = binder
                        .dispatch_event(&source, "click", &[], RaiseEvent, |_| {
                            panic!("a suppressed recursive event must not execute");
                        })
                        .unwrap();
                    assert_eq!(nested, None);
                })
                .unwrap();
            assert_eq!(ran, Some(()));
            assert_eq!(binder.raise_event(&source, "Click", &[]).unwrap().len(), 1);
        }

        #[test]
        fn recursion_guard_distinguishes_events_and_object_identities() {
            let binder = EventBinder::new();
            let first = source();
            let second = source();
            binder
                .dispatch_event(&first, "Click", &[], RaiseEvent, |_| {
                    assert_eq!(binder.raise_event(&first, "Change", &[]).unwrap().len(), 1);
                    assert_eq!(binder.raise_event(&second, "Click", &[]).unwrap().len(), 1);
                })
                .unwrap();
        }

        #[test]
        fn event_context_is_scoped_to_execution_and_restored_after_nested_calls() {
            let binder = EventBinder::new();
            let source = source();
            assert_eq!(binder.current_event(), None);
            binder
                .dispatch_event(&source, "click", &[], System, |_| {
                    let outer = EventContext {
                        source: source.id(),
                        event: "Click".into(),
                        trigger: System,
                    };
                    assert_eq!(binder.current_event(), Some(outer.clone()));
                    binder
                        .dispatch_event(&source, "change", &[], RaiseEvent, |_| {
                            assert_eq!(
                                binder.current_event(),
                                Some(EventContext {
                                    source: source.id(),
                                    event: "Change".into(),
                                    trigger: RaiseEvent,
                                })
                            );
                        })
                        .unwrap();
                    assert_eq!(binder.current_event(), Some(outer));
                })
                .unwrap();
            assert_eq!(binder.current_event(), None);
        }

        #[test]
        fn event_context_unwinds_after_executor_panics() {
            let binder = EventBinder::new();
            let source = source();
            let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = binder.dispatch_event(&source, "Click", &[], RaiseEvent, |_| {
                    panic!("synthetic executor failure");
                });
            }));
            assert!(unwind.is_err());
            assert_eq!(binder.current_event(), None);
            assert_eq!(binder.raise_event(&source, "Click", &[]).unwrap().len(), 1);
        }

        #[test]
        fn aevents_returns_the_other_object_and_binding_metadata() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "click", &handler, "log", Some(1))
                .unwrap();
            let outgoing = binder.aevents(&source, None);
            assert_eq!(
                outgoing,
                [EventBindingRow {
                    other_is_source: false,
                    other: handler.id(),
                    event: "Click".into(),
                    delegate: "Log".into(),
                    flags: EventFlags::AFTER,
                }]
            );
            assert_eq!(
                binder.aevents(&handler, None),
                [EventBindingRow {
                    other_is_source: true,
                    other: source.id(),
                    ..outgoing[0].clone()
                }]
            );
        }

        #[test]
        fn aevents_role_filters_can_query_a_self_binding_once() {
            let binder = EventBinder::new();
            let object = registered_object(vec![Member::event("Click"), Member::method("Log")]);
            binder
                .bind_event(&object, "Click", &object, "Log", None)
                .unwrap();
            assert_eq!(binder.aevents(&object, None).len(), 1);
            assert!(!binder.aevents(&object, Some(EventBindingFilter::Source))[0].other_is_source);
            assert!(binder.aevents(&object, Some(EventBindingFilter::Handler))[0].other_is_source);
            assert_eq!(binder.unbind_events(&object, None, None, None), 1);
        }

        #[test]
        fn unbind_exact_match_preserves_other_delegates_and_other_events() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            for (event, delegate) in [("Click", "Handle"), ("Click", "Log"), ("Change", "Log")] {
                binder
                    .bind_event(&source, event, &handler, delegate, None)
                    .unwrap();
            }
            assert_eq!(
                binder.unbind_events(&source, Some("CLICK"), Some(&handler), Some("HaNdLe")),
                1
            );
            assert_eq!(
                binder.unbind_events(&source, Some("click"), Some(&handler), Some("Handle")),
                0
            );
            assert_eq!(binder.aevents(&source, None).len(), 2);
            assert_eq!(binder.unbind_events(&source, Some("Click"), None, None), 1);
            assert_eq!(binder.aevents(&source, None)[0].event, "Change");
        }

        #[test]
        fn unbind_by_event_and_handler_keeps_other_handlers() {
            let binder = EventBinder::new();
            let source = source();
            let first = handler();
            let second = handler();
            binder
                .bind_event(&source, "Click", &first, "Handle", None)
                .unwrap();
            binder
                .bind_event(&source, "Click", &first, "Log", None)
                .unwrap();
            binder
                .bind_event(&source, "Click", &second, "Log", None)
                .unwrap();
            assert_eq!(
                binder.unbind_events(&source, Some("Click"), Some(&first), None),
                2
            );
            assert_eq!(binder.aevents(&source, None)[0].other, second.id());
        }

        #[test]
        fn unbind_by_object_removes_incoming_and_outgoing_links() {
            let binder = EventBinder::new();
            let first = handler();
            let second = handler();
            let third = handler();
            binder
                .bind_event(&first, "OnEvent", &second, "Handle", None)
                .unwrap();
            binder
                .bind_event(&second, "OnEvent", &third, "Handle", None)
                .unwrap();
            binder
                .bind_event(&third, "OnEvent", &first, "Handle", None)
                .unwrap();
            assert_eq!(binder.aevents(&second, None).len(), 2);
            assert_eq!(binder.unbind_events(&second, None, None, None), 2);
            assert!(binder.aevents(&second, None).is_empty());
            assert_eq!(binder.aevents(&first, None).len(), 1);
        }

        #[test]
        fn unbinding_during_dispatch_preserves_the_current_plan() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            binder
                .bind_event(&source, "Click", &handler, "Handle", None)
                .unwrap();
            binder
                .dispatch_event(&source, "Click", &[], RaiseEvent, |plan| {
                    assert_eq!(binder.unbind_events(&source, None, None, None), 1);
                    assert_eq!(
                        calls(plan),
                        [
                            (BeforeDelegate, handler.id(), "Handle"),
                            (Native, source.id(), "Click"),
                        ]
                    );
                })
                .unwrap();
            assert_eq!(binder.raise_event(&source, "Click", &[]).unwrap().len(), 1);
        }

        #[test]
        fn released_endpoints_are_removed_from_active_bindings() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            {
                let temporary =
                    registered_object(vec![Member::event("Click"), Member::method("Handle")]);
                binder
                    .bind_event(&source, "Click", &temporary, "Handle", None)
                    .unwrap();
                binder
                    .bind_event(&temporary, "Click", &handler, "Handle", None)
                    .unwrap();
            }
            assert!(binder.aevents(&handler, None).is_empty());
            let plan = binder.raise_event(&source, "Click", &[]).unwrap();
            assert_eq!(calls(&plan), [(Native, source.id(), "Click")]);
        }

        #[test]
        fn missing_and_nonpublic_binding_members_are_rejected() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "Absent", &handler, "Handle", None),
                Err(OopError::InvalidArgument)
            );
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Absent", None),
                Err(OopError::InvalidArgument)
            );
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "HiddenMethod", None),
                Err(OopError::MemberNotPublic)
            );
            assert_eq!(
                binder.bind_event(&source, "PrivateCall", &handler, "Handle", None),
                Err(OopError::MemberNotPublic)
            );
            assert_eq!(
                binder.raise_event(&source, "PrivateCall", &[]),
                Err(OopError::MemberNotPublic)
            );
        }

        #[test]
        fn binding_a_member_to_itself_is_rejected_but_two_objects_are_allowed() {
            let binder = EventBinder::new();
            let first = handler();
            let second = handler();
            assert_eq!(
                binder.bind_event(&first, "OnEvent", &first, "onevent", None),
                Err(OopError::InvalidArgument)
            );
            assert_eq!(
                binder.bind_event(&first, "OnEvent", &second, "onevent", None),
                Ok(1)
            );
        }

        #[test]
        fn properties_are_valid_sources_and_cannot_be_delegates() {
            let binder = EventBinder::new();
            let source = source();
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "Click", &source, "Caption", None),
                Err(OopError::InvalidArgument)
            );
            binder
                .bind_event(&source, "Caption", &handler, "Handle", None)
                .unwrap();
            let plan = binder.raise_event(&source, "Caption", &[]).unwrap();
            assert_eq!(
                calls(&plan),
                [
                    (BeforeDelegate, handler.id(), "Handle"),
                    (AssignProperty, source.id(), "Caption"),
                ]
            );
            assert!(
                plan.iter()
                    .all(|invocation| invocation.arguments.as_ref() == ["old".into()])
            );
        }

        #[test]
        fn property_assignment_plan_receives_the_new_value() {
            let binder = EventBinder::new();
            let source = source();
            let args = ["new".into()];
            let plan = binder
                .event_plan(&source, "Caption", &args, MethodCall)
                .unwrap();
            assert_eq!(calls(&plan), [(AssignProperty, source.id(), "Caption")]);
            assert_eq!(&*plan[0].arguments, &args);
            assert_eq!(
                binder.event_plan(&source, "Caption", &[], MethodCall),
                Err(OopError::InvalidArgument)
            );
        }

        #[test]
        fn invocation_fails_if_delegate_declares_too_few_parameters() {
            let binder = EventBinder::new();
            let source = source();
            let handler = registered_object(vec![Member::method("Handle").with_parameters(
                MethodParameters {
                    count: 1,
                    by_reference: false,
                },
            )]);
            binder
                .bind_event(&source, "Click", &handler, "Handle", None)
                .unwrap();
            assert_eq!(
                binder.raise_event(&source, "Click", &[1.into(), 2.into()]),
                Err(OopError::TooManyArguments)
            );
            assert_eq!(
                binder
                    .raise_event(&source, "Click", &[1.into()])
                    .unwrap()
                    .len(),
                2
            );
        }

        #[test]
        fn invocation_validates_the_native_parameter_limit() {
            let binder = EventBinder::new();
            let source = registered_object(vec![Member::event("Click").with_parameters(
                MethodParameters {
                    count: 0,
                    by_reference: false,
                },
            )]);
            assert_eq!(
                binder.raise_event(&source, "Click", &[1.into()]),
                Err(OopError::TooManyArguments)
            );
        }

        #[test]
        fn by_reference_source_can_bind_but_cannot_raise() {
            let binder = EventBinder::new();
            let source = registered_object(vec![Member::event("Click").with_parameters(
                MethodParameters {
                    count: 1,
                    by_reference: true,
                },
            )]);
            let handler = handler();
            assert_eq!(
                binder.bind_event(&source, "Click", &handler, "Handle", None),
                Ok(1)
            );
            assert_eq!(
                binder.raise_event(&source, "Click", &[1.into()]),
                Err(OopError::EventArgumentsByReference)
            );
        }
    }
}
