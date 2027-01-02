//! The project's source: which types it declares, and what the names in it refer to.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context, Result, anyhow, bail};
use tree_sitter::{Node, Parser, Tree};

use crate::{
    classes::{Library, Module},
    consts::{Const, parse_literal},
};

/// A type's canonical name, such as `java.util` and `[Map, Entry]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClassName {
    pub package: String,
    pub path: Vec<String>,
}

impl ClassName {
    pub fn new(package: &str, name: &str) -> Self {
        Self {
            package: package.to_owned(),
            path: vec![name.to_owned()],
        }
    }

    pub fn member(&self, name: &str) -> Self {
        let mut member = self.clone();
        member.path.push(name.to_owned());
        member
    }

    pub fn from_binary(name: &str) -> Self {
        let (package, class) = name.rsplit_once('/').unwrap_or(("", name));
        Self {
            package: package.replace('/', "."),
            path: class.split('$').map(str::to_owned).collect(),
        }
    }

    pub fn binary(&self) -> String {
        format!("{}/{}", self.package.replace('.', "/"), self.path.join("$"))
    }

    /// The name with its package, as Java code writes it.
    pub fn full(&self) -> String {
        let path = self.path.join(".");
        if self.package.is_empty() {
            path
        } else {
            format!("{}.{path}", self.package)
        }
    }

    pub fn is(&self, name: &str) -> bool {
        self.full() == name
    }
}

/// Source text in which every type name has been resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Text(String),
    Class(ClassName),
    /// A type variable, with the type that declares it, or `None` if a method does.
    Var(String, Option<TypeId>),
    Annotation(Vec<Piece>),
}

pub type Pieces = Vec<Piece>;

pub fn text(text: impl Into<String>) -> Piece {
    Piece::Text(text.into())
}

pub type TypeId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Class,
    Interface,
    Enum,
    Record,
    Annotation,
}

/// From least to most access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Private,
    Package,
    Protected,
    Public,
}

pub struct Source {
    path: PathBuf,
    text: String,
    tree: Tree,
    /// `import module a.b;`
    modules: Vec<String>,
}

struct Unit<'a> {
    source: &'a Source,
    package: String,
    /// `import a.b.C;`, by simple name.
    imports: HashMap<String, String>,
    /// `import a.b.*;`
    wildcards: Vec<String>,
    /// `import static a.b.C.D;`, as `(a.b.C, D)`.
    static_imports: Vec<(String, String)>,
    static_wildcards: Vec<String>,
    /// The packages that come from `import module`.
    module_packages: Vec<String>,
}

pub struct Type<'a> {
    pub name: ClassName,
    pub kind: Kind,
    pub node: Node<'a>,
    pub outer: Option<TypeId>,
    unit: usize,
    pub type_params: Vec<String>,
}

impl Type<'_> {
    pub fn simple_name(&self) -> &str {
        self.name.path.last().expect("a name")
    }
}

/// The types that a type extends and implements.
#[derive(Debug, Default)]
pub struct Supers {
    pub class: Option<Pieces>,
    pub interfaces: Vec<Pieces>,
}

/// Where a name appears, which decides what it refers to.
#[derive(Debug, Clone)]
pub struct Scope {
    unit: usize,
    ty: Option<TypeId>,
    /// In a type's header, its own members aren't in scope yet.
    header: bool,
    pub method_vars: Vec<String>,
}

/// What can come before the name of a package or a module.
#[derive(Debug, Default)]
pub struct Header {
    pub doc: Option<String>,
    pub annotations: Vec<Piece>,
}

/// The parts of a module's declaration that matter to other modules.
pub struct ModuleDeclaration {
    pub name: String,
    pub is_open: bool,
    pub header: Header,
    pub directives: Vec<Directive>,
}

pub enum Directive {
    /// `requires transitive`, which is `static` if the module can be missing at run time.
    Requires {
        module: String,
        optional: bool,
    },
    /// Without any modules, it is for all of them.
    Exports {
        package: String,
        to: Vec<String>,
    },
    Opens {
        package: String,
        to: Vec<String>,
    },
    Provides(String),
    Uses(String),
}

pub struct Project<'a> {
    pub generated: bool,
    units: Vec<Unit<'a>>,
    pub types: Vec<Type<'a>>,
    by_name: HashMap<ClassName, TypeId>,
    /// The declaration of each package that has a `package-info.java`.
    package_nodes: BTreeMap<String, (usize, Node<'a>)>,
    module_nodes: Vec<(usize, Node<'a>)>,
    /// The modules declared in the sources.
    modules: HashMap<String, Module>,
    pub library: &'a Library,
    supers: RefCell<HashMap<TypeId, Rc<Supers>>>,
    evaluating: RefCell<HashSet<usize>>,
}

/// Reads every file whose name ends with `suffix`. `prepare` adjusts the text before it is parsed.
pub fn read_sources(
    root: &Path,
    suffix: &str,
    prepare: fn(String) -> String,
) -> Result<Vec<Source>> {
    let mut paths = Vec::new();
    find_files(root, suffix, &mut paths)?;
    paths.sort();
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_java::LANGUAGE.into())?;
    let mut sources = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut text = prepare(text);
        let mut modules = Vec::new();
        let tree = loop {
            let tree = parser
                .parse(&text, None)
                .context("the parser gave no result")?;
            let Some(error) = find_error(tree.root_node()) else {
                break tree;
            };
            // The grammar wants the annotations of `String @A ... names` after the dots.
            if let Some((start, dots)) = annotated_dots(&text, error.byte_range()) {
                let annotation = format!("...{}", &text[start..dots]);
                text.replace_range(start..dots + 3, &annotation);
                continue;
            }
            // The grammar doesn't know these imports, so they are read here and blanked out.
            let row = error.start_position().row;
            let Some((range, module)) = module_import(&text, row) else {
                bail!("{}: cannot parse this Java code", position(&path, error));
            };
            modules.push(module);
            text.replace_range(range.clone(), &" ".repeat(range.len()));
        };
        sources.push(Source {
            path,
            text,
            tree,
            modules,
        });
    }
    Ok(sources)
}

/// Finds `@A ...` and where its dots are.
fn annotated_dots(text: &str, range: Range<usize>) -> Option<(usize, usize)> {
    let found = text[range.clone()].match_indices("...");
    found.into_iter().find_map(|(dots, _)| {
        let dots = range.start + dots;
        let before = text[..dots].trim_end();
        let name = before.trim_end_matches(|c: char| c.is_alphanumeric() || "_$.".contains(c));
        let start = name.strip_suffix('@')?.len();
        (name.len() < before.len()).then_some((start, dots))
    })
}

/// Finds `import module a.b;` in a line.
fn module_import(text: &str, row: usize) -> Option<(Range<usize>, String)> {
    let start = text.split_inclusive('\n').take(row).map(str::len).sum();
    let line = text[start..].lines().next()?;
    let mut offset = 0;
    for statement in line.split_inclusive(';') {
        let words: Vec<&str> = statement.trim_end_matches(';').split_whitespace().collect();
        if let ["import", "module", name] = words[..]
            && statement.ends_with(';')
        {
            let start = start + offset;
            return Some((start..start + statement.len(), name.to_owned()));
        }
        offset += statement.len();
    }
    None
}

pub fn find_files(directory: &Path, suffix: &str, found: &mut Vec<PathBuf>) -> Result<()> {
    let entries = std::fs::read_dir(directory)
        .with_context(|| format!("cannot read folder {}", directory.display()))?;
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            find_files(&path, suffix, found)?;
        } else if path.to_str().is_some_and(|name| name.ends_with(suffix)) {
            found.push(path);
        }
    }
    Ok(())
}

fn find_error(node: Node) -> Option<Node> {
    if !node.has_error() {
        return None;
    }
    // The grammar doesn't know the newest syntax, but the interface doesn't depend on what is
    // inside a body, as long as it is clear where the body ends.
    if matches!(node.kind(), "block" | "constructor_body")
        && children(node)
            .last()
            .is_some_and(|end| end.kind() == "}" && !end.is_missing())
    {
        return None;
    }
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    children(node).into_iter().find_map(find_error)
}

/// Outside any type.
fn file_scope(unit: usize) -> Scope {
    Scope {
        unit,
        ty: None,
        header: false,
        method_vars: Vec::new(),
    }
}

fn position(path: &Path, node: Node) -> String {
    format!("{}:{}", path.display(), node.start_position().row + 1)
}

/// All children, including punctuation and comments.
pub fn children(node: Node) -> Vec<Node> {
    node.children(&mut node.walk()).collect()
}

pub fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    children(node)
        .into_iter()
        .find(|child| child.kind() == kind)
}

fn is_comment(node: Node) -> bool {
    matches!(node.kind(), "block_comment" | "line_comment")
}

pub fn type_kind(node: Node) -> Option<Kind> {
    Some(match node.kind() {
        "class_declaration" => Kind::Class,
        "interface_declaration" => Kind::Interface,
        "enum_declaration" => Kind::Enum,
        "record_declaration" => Kind::Record,
        "annotation_type_declaration" => Kind::Annotation,
        _ => return None,
    })
}

impl<'a> Project<'a> {
    /// `generated` is for `.ilock` files, which list everything that Java would otherwise imply.
    pub fn new(sources: &'a [Source], library: &'a Library, generated: bool) -> Result<Self> {
        let mut project = Self {
            generated,
            units: Vec::new(),
            types: Vec::new(),
            by_name: HashMap::new(),
            package_nodes: BTreeMap::new(),
            module_nodes: Vec::new(),
            modules: HashMap::new(),
            library,
            supers: RefCell::default(),
            evaluating: RefCell::default(),
        };
        for source in sources {
            project.add_source(source)?;
        }
        for index in 0..project.units.len() {
            project.units[index].module_packages = project.module_packages(index)?;
        }
        Ok(project)
    }

    /// The packages exported by the modules that a file imports, and by the ones that they pass on.
    fn module_packages(&self, unit: usize) -> Result<Vec<String>> {
        let source = self.units[unit].source;
        let mut packages = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = source.modules.clone();
        while let Some(name) = queue.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let module = match self.modules.get(&name) {
                Some(module) => module,
                None => self.library.module(&name)?.with_context(|| {
                    format!(
                        "{}: cannot find module {name}; is a library missing from --classpath?",
                        source.path.display()
                    )
                })?,
            };
            packages.extend(module.exports.iter().cloned());
            queue.extend(module.transitive.iter().cloned());
        }
        Ok(packages)
    }

    /// The Javadoc and annotations of each package.
    pub fn packages(&self) -> Result<BTreeMap<String, Header>> {
        let headers = self.package_nodes.iter();
        headers
            .map(|(name, (unit, node))| Ok((name.clone(), self.header(*unit, *node)?)))
            .collect()
    }

    fn header(&self, unit: usize, node: Node) -> Result<Header> {
        Ok(Header {
            doc: doc_comment(node, &self.units[unit].source.text),
            annotations: self.annotations(&file_scope(unit), node)?,
        })
    }

    /// The modules, with the file that declares each.
    pub fn module_declarations(&self) -> Result<Vec<(&'a Path, ModuleDeclaration)>> {
        let modules = self.module_nodes.iter();
        modules
            .map(|(unit, node)| {
                let path = self.units[*unit].source.path.as_path();
                Ok((path, self.module_declaration(*unit, *node)?))
            })
            .collect()
    }

    fn module_declaration(&self, unit: usize, node: Node) -> Result<ModuleDeclaration> {
        let source = &self.units[unit].source.text;
        let names = |node: Node, field: &str| -> Vec<String> {
            let mut cursor = node.walk();
            let names = node.children_by_field_name(field, &mut cursor);
            names.map(|n| dotted(n, source)).collect::<Vec<_>>()
        };
        let name = |node: Node, field: &str| names(node, field).pop().unwrap_or_default();
        let nodes = node.child_by_field_name("body").map(children);
        let nodes: Vec<Node> = nodes
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n.is_named() && !is_comment(*n))
            // The grammar can put each inside a `module_directive`.
            .map(|n| {
                n.named_child(0)
                    .filter(|_| n.kind() == "module_directive")
                    .unwrap_or(n)
            })
            .collect();
        let exported: HashSet<String> = nodes
            .iter()
            .filter(|n| n.kind() == "exports_module_directive")
            .map(|n| name(*n, "package"))
            .collect();
        let service = |node: Node, field: &str| -> Result<Option<String>> {
            if self.generated {
                return Ok(Some(name(node, field)));
            }
            let node = node.child_by_field_name(field).context("a bad directive")?;
            let Piece::Class(class) = self.resolve_name(&file_scope(unit), node)? else {
                bail!("a bad service");
            };
            // Other modules can't use or implement one that they can't see.
            let is_hidden = self.find(&class).is_some() && !exported.contains(&class.package)
                || !self.is_nameable(&class)?;
            Ok((!is_hidden).then(|| class.full()))
        };
        let mut directives = Vec::new();
        for node in nodes {
            directives.extend(match node.kind() {
                "requires_module_directive" => {
                    let modifiers = names(node, "modifiers");
                    let has = |modifier: &str| modifiers.iter().any(|m| m == modifier);
                    has("transitive").then(|| Directive::Requires {
                        module: name(node, "module"),
                        optional: has("static"),
                    })
                }
                "exports_module_directive" => Some(Directive::Exports {
                    package: name(node, "package"),
                    to: names(node, "modules"),
                }),
                "opens_module_directive" => Some(Directive::Opens {
                    package: name(node, "package"),
                    to: names(node, "modules"),
                }),
                "provides_module_directive" => service(node, "provided")?.map(Directive::Provides),
                "uses_module_directive" => service(node, "type")?.map(Directive::Uses),
                _ => None,
            });
        }
        Ok(ModuleDeclaration {
            name: name(node, "name"),
            is_open: child(node, "open").is_some(),
            header: self.header(unit, node)?,
            directives,
        })
    }

    fn add_module(&mut self, node: Node, source: &str) {
        let name = |node: Node, field| {
            let name = node.child_by_field_name(field);
            name.map(|n| dotted(n, source)).unwrap_or_default()
        };
        let mut module = Module {
            name: name(node, "name"),
            ..Module::default()
        };
        let body = node.child_by_field_name("body");
        for directive in body.map(children).unwrap_or_default() {
            match directive.kind() {
                // Exports to specific modules aren't for everyone.
                "exports_module_directive" if child(directive, "to").is_none() => {
                    module.exports.push(name(directive, "package"));
                }
                "requires_module_directive" if contains(directive, &["transitive"]) => {
                    module.transitive.push(name(directive, "module"));
                }
                _ => {}
            }
        }
        self.modules.insert(module.name.clone(), module);
    }

    fn add_source(&mut self, source: &'a Source) -> Result<()> {
        let index = self.units.len();
        let mut unit = Unit {
            source,
            package: String::new(),
            imports: HashMap::new(),
            wildcards: vec!["java.lang".into()],
            static_imports: Vec::new(),
            static_wildcards: Vec::new(),
            module_packages: Vec::new(),
        };
        let mut types = Vec::new();
        for node in children(source.tree.root_node()) {
            let name = || {
                children(node)
                    .into_iter()
                    .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))
                    .map(|n| dotted(n, &source.text))
                    .unwrap_or_default()
            };
            // With several annotations, the grammar can take `package p;` for a variable.
            let is_package = node.kind() == "local_variable_declaration"
                && field_text(node, "type", &source.text) == "package";
            match node.kind() {
                _ if is_package || node.kind() == "package_declaration" => {
                    unit.package = match node.child_by_field_name("declarator") {
                        Some(declarator) => field_text(declarator, "name", &source.text),
                        None => name(),
                    };
                    if self.generated || source.path.ends_with("package-info.java") {
                        let package = unit.package.clone();
                        self.package_nodes.insert(package, (index, node));
                    }
                }
                "import_declaration" => {
                    let name = name();
                    let is_static = child(node, "static").is_some();
                    let wildcard = child(node, "asterisk").is_some();
                    match (is_static, wildcard) {
                        (true, true) => unit.static_wildcards.push(name),
                        (false, true) => unit.wildcards.push(name),
                        (true, false) => {
                            let (class, member) =
                                name.rsplit_once('.').context("a bad static import")?;
                            unit.static_imports.push((class.into(), member.into()));
                        }
                        (false, false) => {
                            let simple = name.rsplit('.').next().unwrap_or_default().to_owned();
                            unit.imports.insert(simple, name);
                        }
                    }
                }
                "module_declaration" => {
                    self.module_nodes.push((index, node));
                    self.add_module(node, &source.text);
                }
                _ if type_kind(node).is_some() => types.push(node),
                _ => {}
            }
        }
        let package = unit.package.clone();
        self.units.push(unit);
        for node in types {
            self.add_type(index, node, None, &package)?;
        }
        Ok(())
    }

    fn add_type(
        &mut self,
        unit: usize,
        node: Node<'a>,
        outer: Option<TypeId>,
        package: &str,
    ) -> Result<()> {
        let source = self.units[unit].source;
        let simple = field_text(node, "name", &source.text);
        let name = match outer {
            Some(outer) => self.types[outer].name.member(&simple),
            None => ClassName::new(package, &simple),
        };
        let id = self.types.len();
        if self.by_name.insert(name.clone(), id).is_some() {
            bail!(
                "{}: {simple} is declared twice",
                position(&source.path, node)
            );
        }
        self.types.push(Type {
            name,
            kind: type_kind(node).expect("a type declaration"),
            node,
            outer,
            unit,
            type_params: type_params(node, &source.text),
        });
        for member in members(node) {
            if type_kind(member).is_some() {
                self.add_type(unit, member, Some(id), package)?;
            }
        }
        Ok(())
    }

    pub fn find(&self, name: &ClassName) -> Option<TypeId> {
        self.by_name.get(name).copied()
    }

    pub fn text(&self, ty: TypeId, node: Node) -> &'a str {
        &self.units[self.types[ty].unit].source.text[node.byte_range()]
    }

    pub fn doc(&self, ty: TypeId, node: Node) -> Option<String> {
        doc_comment(node, &self.units[self.types[ty].unit].source.text)
    }

    pub fn same_file(&self, a: TypeId, b: TypeId) -> bool {
        self.types[a].unit == self.types[b].unit
    }

    /// The access that a member of `ty`, or a type nested in it, is declared with.
    pub fn access(&self, ty: Option<TypeId>, node: Node) -> Access {
        let modifiers = modifiers(node);
        let implicit =
            ty.is_some_and(|ty| matches!(self.types[ty].kind, Kind::Interface | Kind::Annotation));
        if modifiers.contains(&"private") {
            Access::Private
        } else if modifiers.contains(&"public") || implicit {
            Access::Public
        } else if modifiers.contains(&"protected") {
            Access::Protected
        } else {
            Access::Package
        }
    }

    /// The scope of a type's own header.
    pub fn header_scope(&self, ty: TypeId) -> Scope {
        Scope {
            header: true,
            ..self.body_scope(ty)
        }
    }

    pub fn body_scope(&self, ty: TypeId) -> Scope {
        Scope {
            unit: self.types[ty].unit,
            ty: Some(ty),
            header: false,
            method_vars: Vec::new(),
        }
    }

    pub fn method_scope(&self, ty: TypeId, node: Node) -> Scope {
        let method_vars = type_params(node, &self.units[self.types[ty].unit].source.text);
        Scope {
            method_vars,
            ..self.body_scope(ty)
        }
    }

    fn at(&self, scope: &Scope, node: Node) -> String {
        position(&self.units[scope.unit].source.path, node)
    }

    pub fn source_text(&self, scope: &Scope, node: Node) -> &'a str {
        &self.units[scope.unit].source.text[node.byte_range()]
    }

    fn exists(&self, name: &ClassName) -> bool {
        self.by_name.contains_key(name) || self.library.contains(&name.binary())
    }

    /// Whether a type is, or inherits from, the one with this name.
    pub fn is_subtype(&self, name: &ClassName, parent: &str) -> Result<bool> {
        let mut queue = vec![name.clone()];
        let mut seen = HashSet::new();
        while let Some(name) = queue.pop() {
            if name.is(parent) {
                return Ok(true);
            }
            if seen.insert(name.clone()) {
                queue.extend(self.super_names(&name)?);
            }
        }
        Ok(false)
    }

    /// The direct supertypes of any type, without their arguments.
    fn super_names(&self, name: &ClassName) -> Result<Vec<ClassName>> {
        if let Some(id) = self.find(name) {
            let supers = self.supers(id)?;
            return Ok(supers
                .class
                .iter()
                .chain(&supers.interfaces)
                .filter_map(|t| class_of(t))
                .collect());
        }
        Ok(match self.library.get(&name.binary())? {
            Some(class) => class
                .supers
                .iter()
                .map(|name| ClassName::from_binary(name))
                .collect(),
            None => Vec::new(),
        })
    }

    pub fn supers(&self, id: TypeId) -> Result<Rc<Supers>> {
        if let Some(supers) = self.supers.borrow().get(&id) {
            return Ok(supers.clone());
        }
        let node = self.types[id].node;
        let scope = self.header_scope(id);
        let mut supers = Supers::default();
        if let Some(superclass) = node.child_by_field_name("superclass") {
            for ty in children(superclass).into_iter().filter(|n| is_type(*n)) {
                supers.class = Some(self.resolve_type(&scope, ty)?);
            }
        }
        for clause in ["super_interfaces", "extends_interfaces"] {
            if let Some(clause) = child(node, clause) {
                supers.interfaces.extend(self.type_list(&scope, clause)?);
            }
        }
        let supers = Rc::new(supers);
        self.supers.borrow_mut().insert(id, supers.clone());
        Ok(supers)
    }

    /// The types in a clause such as `implements A, B`.
    pub fn type_list(&self, scope: &Scope, clause: Node) -> Result<Vec<Pieces>> {
        let list = child(clause, "type_list").unwrap_or(clause);
        children(list)
            .into_iter()
            .filter(|n| is_type(*n))
            .map(|n| self.resolve_type(scope, n))
            .collect()
    }

    /// Finds a member type, including inherited ones.
    fn member_type(&self, owner: &ClassName, name: &str) -> Result<Option<ClassName>> {
        let mut queue = vec![owner.clone()];
        let mut seen = HashSet::new();
        while let Some(owner) = queue.pop() {
            let member = owner.member(name);
            if self.exists(&member) {
                return Ok(Some(member));
            }
            if seen.insert(owner.clone()) {
                queue.extend(self.super_names(&owner)?);
            }
        }
        Ok(None)
    }

    /// Resolves a simple type name, following the order in the Java Language Specification.
    fn resolve_simple(&self, scope: &Scope, name: &str) -> Result<Option<Piece>> {
        if scope.method_vars.iter().any(|var| var == name) {
            return Ok(Some(Piece::Var(name.to_owned(), None)));
        }
        let mut header = scope.header;
        let mut next = scope.ty;
        while let Some(id) = next {
            let ty = &self.types[id];
            if ty.type_params.iter().any(|var| var == name) {
                return Ok(Some(Piece::Var(name.to_owned(), Some(id))));
            }
            if !header && let Some(member) = self.member_type(&ty.name, name)? {
                return Ok(Some(Piece::Class(member)));
            }
            if ty.name.path.last().is_some_and(|last| last == name) {
                return Ok(Some(Piece::Class(ty.name.clone())));
            }
            header = false;
            next = ty.outer;
        }
        let unit = &self.units[scope.unit];
        if let Some(import) = unit.imports.get(name) {
            let class = self.resolve_canonical(import)?;
            return class.map(Piece::Class).map(Some).ok_or_else(|| {
                anyhow!("cannot find {import}; is a library missing from --classpath?")
            });
        }
        for (class, member) in &unit.static_imports {
            if member == name
                && let Some(class) = self.resolve_canonical(class)?
                && let Some(member) = self.member_type(&class, name)?
            {
                return Ok(Some(Piece::Class(member)));
            }
        }
        let sibling = ClassName::new(&unit.package, name);
        if self.exists(&sibling) {
            return Ok(Some(Piece::Class(sibling)));
        }
        for wildcard in &unit.wildcards {
            let class = ClassName::new(wildcard, name);
            if self.is_public(&class)? {
                return Ok(Some(Piece::Class(class)));
            }
        }
        for wildcard in unit.wildcards.iter().chain(&unit.static_wildcards) {
            if let Some(class) = self.resolve_canonical(wildcard)?
                && let Some(member) = self.member_type(&class, name)?
            {
                return Ok(Some(Piece::Class(member)));
            }
        }
        for package in &unit.module_packages {
            let class = ClassName::new(package, name);
            if self.is_public(&class)? {
                return Ok(Some(Piece::Class(class)));
            }
        }
        Ok(None)
    }

    fn is_public(&self, name: &ClassName) -> Result<bool> {
        if let Some(id) = self.find(name) {
            return Ok(self.access(None, self.types[id].node) == Access::Public);
        }
        Ok(self
            .library
            .get(&name.binary())?
            .is_some_and(|class| class.public))
    }

    /// Resolves a name that starts with a package, as in an import.
    fn resolve_canonical(&self, name: &str) -> Result<Option<ClassName>> {
        let parts: Vec<&str> = name.split('.').collect();
        for split in (0..parts.len()).rev() {
            let mut class = ClassName::new(&parts[..split].join("."), parts[split]);
            if !self.exists(&class) {
                continue;
            }
            for part in &parts[split + 1..] {
                match self.member_type(&class, part)? {
                    Some(member) => class = member,
                    None => return Ok(None),
                }
            }
            return Ok(Some(class));
        }
        Ok(None)
    }

    /// Resolves a name such as `Map.Entry` or `java.util.Map`.
    fn resolve_dotted(&self, scope: &Scope, name: &str) -> Result<Option<Piece>> {
        let mut parts = name.split('.');
        let first = parts.next().unwrap_or_default();
        match self.resolve_simple(scope, first)? {
            Some(Piece::Class(mut class)) => {
                for part in parts {
                    match self.member_type(&class, part)? {
                        Some(member) => class = member,
                        None => return Ok(None),
                    }
                }
                Ok(Some(Piece::Class(class)))
            }
            Some(var) => Ok(Some(var)),
            None => Ok(self.resolve_canonical(name)?.map(Piece::Class)),
        }
    }

    fn resolve_name(&self, scope: &Scope, node: Node) -> Result<Piece> {
        let name = dotted(node, &self.units[scope.unit].source.text);
        self.resolve_dotted(scope, &name)
            .with_context(|| self.at(scope, node))?
            .ok_or_else(|| {
                anyhow!(
                    "{}: cannot find type {name}; is a library missing from --classpath?",
                    self.at(scope, node)
                )
            })
    }

    pub fn resolve_type(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        let mut out = Vec::new();
        match node.kind() {
            "type_identifier" | "identifier" | "scoped_identifier" => {
                out.push(self.resolve_name(scope, node)?);
            }
            "scoped_type_identifier" => self.resolve_scoped(scope, node, &mut out)?,
            "generic_type" | "annotated_type" => {
                for part in children(node).into_iter().filter(|n| !is_comment(*n)) {
                    out.extend(self.resolve_type(scope, part)?);
                }
            }
            "array_type" => {
                let element = node
                    .child_by_field_name("element")
                    .context("a bad array type")?;
                out.extend(self.resolve_type(scope, element)?);
                out.extend(self.dimensions(scope, node)?);
            }
            "type_arguments" => {
                out.push(text("<"));
                let arguments = children(node).into_iter().filter(|n| is_type(*n));
                for (i, argument) in arguments.enumerate() {
                    if i > 0 {
                        out.push(text(", "));
                    }
                    out.extend(self.resolve_type(scope, argument)?);
                }
                out.push(text(">"));
            }
            "wildcard" => {
                for part in children(node) {
                    match part.kind() {
                        "?" => out.push(text("?")),
                        "extends" | "super" => out.push(text(format!(" {} ", part.kind()))),
                        _ if is_comment(part) => {}
                        _ => out.extend(self.resolve_type(scope, part)?),
                    }
                }
            }
            "annotation" | "marker_annotation" => out.extend(self.annotation(scope, node)?),
            _ => out.push(text(self.source_text(scope, node))),
        }
        Ok(out)
    }

    /// `Outer.Inner`, where any part may have annotations or type arguments.
    fn resolve_scoped(&self, scope: &Scope, node: Node, out: &mut Pieces) -> Result<()> {
        if !contains(node, &["generic_type", "annotation", "marker_annotation"]) {
            out.push(self.resolve_name(scope, node)?);
            return Ok(());
        }
        let parts = children(node);
        let (outer, name) = (parts[0], parts[parts.len() - 1]);
        let mut annotations = Vec::new();
        for part in &parts[1..parts.len() - 1] {
            if part.kind().ends_with("annotation") {
                annotations.extend(self.annotation(scope, *part)?);
            }
        }
        if !contains(outer, &["generic_type", "annotation", "marker_annotation"]) {
            let full = format!(
                "{}.{}",
                dotted(outer, &self.units[scope.unit].source.text),
                self.source_text(scope, name)
            );
            if self
                .resolve_dotted(scope, &dotted(outer, &self.units[scope.unit].source.text))?
                .is_none()
                && let Some(class) = self.resolve_canonical(&full)?
            {
                // `java.lang.@Nullable String`
                out.extend(annotations);
                out.push(Piece::Class(class));
                return Ok(());
            }
        }
        out.extend(self.resolve_type(scope, outer)?);
        out.push(text("."));
        out.extend(annotations);
        out.push(text(self.source_text(scope, name)));
        Ok(())
    }

    /// The `[]`s after a type or a name.
    pub fn dimensions(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        let mut out = Vec::new();
        if let Some(dimensions) = node.child_by_field_name("dimensions") {
            for part in children(dimensions) {
                match part.kind() {
                    "annotation" | "marker_annotation" => {
                        let annotation = self.annotation(scope, part)?;
                        if annotation.is_some() {
                            out.push(text(" "));
                        }
                        out.extend(annotation);
                    }
                    "[" => out.push(text("[]")),
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    /// The annotations on a declaration that callers can observe.
    pub fn annotations(&self, scope: &Scope, node: Node) -> Result<Vec<Piece>> {
        let mut out = Vec::new();
        let mut parts = child(node, "modifiers").map(children).unwrap_or_default();
        // These don't have modifiers, or can have more after the type parameters.
        if matches!(
            node.kind(),
            "package_declaration" | "module_declaration" | "method_declaration"
        ) {
            parts.extend(children(node));
        }
        for part in parts {
            if part.kind().ends_with("annotation") {
                out.extend(self.annotation(scope, part)?);
            }
        }
        Ok(out)
    }

    /// An annotation, unless only the compiler or the package itself can see it.
    pub fn annotation(&self, scope: &Scope, node: Node) -> Result<Option<Piece>> {
        let name = node
            .child_by_field_name("name")
            .context("an annotation without a name")?;
        let piece = self.resolve_name(scope, name)?;
        let Piece::Class(class) = &piece else {
            bail!("a bad annotation")
        };
        if self.retention(class)?.as_deref() == Some("SOURCE") || !self.is_nameable(class)? {
            return Ok(None);
        }
        let mut out = vec![text("@"), piece];
        if let Some(arguments) = node.child_by_field_name("arguments") {
            let arguments: Vec<Node> = children(arguments)
                .into_iter()
                .filter(|n| n.is_named() && !is_comment(*n))
                .collect();
            if !arguments.is_empty() {
                out.push(text("("));
                for (i, argument) in arguments.iter().enumerate() {
                    if i > 0 {
                        out.push(text(", "));
                    }
                    out.extend(self.annotation_value(scope, *argument)?);
                }
                out.push(text(")"));
            }
        }
        Ok(Some(Piece::Annotation(out)))
    }

    /// Whether every part of the name is public, so that other packages can write it.
    fn is_nameable(&self, name: &ClassName) -> Result<bool> {
        let Some(id) = self.find(name) else {
            return Ok(true);
        };
        let mut next = Some(id);
        while let Some(id) = next {
            let ty = &self.types[id];
            if self.access(ty.outer, ty.node) != Access::Public {
                return Ok(false);
            }
            next = ty.outer;
        }
        Ok(true)
    }

    fn retention(&self, annotation: &ClassName) -> Result<Option<String>> {
        let Some(id) = self.find(annotation) else {
            let class = self.library.get(&annotation.binary())?;
            return Ok(class.and_then(|class| class.retention.clone()));
        };
        let node = self.types[id].node;
        for part in child(node, "modifiers").map(children).unwrap_or_default() {
            if part.kind() == "annotation" {
                let source = self.text(id, part);
                if field_text(part, "name", &self.units[self.types[id].unit].source.text)
                    .ends_with("Retention")
                {
                    let value = source.trim_end_matches([')', ' ']);
                    let value = value
                        .rsplit(['.', '(', '=', ' '])
                        .next()
                        .unwrap_or_default();
                    return Ok(Some(value.to_owned()));
                }
            }
        }
        Ok(None)
    }

    /// A value given to an annotation element, or its default.
    pub fn annotation_value(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        match node.kind() {
            "element_value_pair" => {
                let value = node
                    .child_by_field_name("value")
                    .context("a bad annotation")?;
                let key = node
                    .child_by_field_name("key")
                    .context("a bad annotation")?;
                let value = self.annotation_value(scope, value)?;
                if self.source_text(scope, key) == "value"
                    && children(node.parent().expect("a parent"))
                        .iter()
                        .filter(|n| n.kind() == "element_value_pair")
                        .count()
                        == 1
                {
                    return Ok(value);
                }
                let mut out = vec![text(format!("{} = ", self.source_text(scope, key)))];
                out.extend(value);
                return Ok(out);
            }
            "element_value_array_initializer" => {
                let mut out = vec![text("{")];
                for value in children(node) {
                    if value.is_named() && !is_comment(value) {
                        if out.len() > 1 {
                            out.push(text(", "));
                        }
                        out.extend(self.annotation_value(scope, value)?);
                    }
                }
                out.push(text("}"));
                return Ok(out);
            }
            "annotation" | "marker_annotation" => {
                return Ok(match self.annotation(scope, node)? {
                    Some(Piece::Annotation(pieces)) => pieces,
                    _ => bail!("{}: this annotation is not public", self.at(scope, node)),
                });
            }
            "class_literal" => {
                let ty = children(node).into_iter().find(|n| is_type(*n));
                let mut out = self.resolve_type(scope, ty.context("a bad class literal")?)?;
                out.push(text(".class"));
                return Ok(out);
            }
            _ => {}
        }
        if let Some(value) = self.evaluate(scope, node)? {
            return Ok(vec![text(value.literal())]);
        }
        // Not a constant, so it has to be an enum constant.
        if let Some((owner, name)) = self.find_field(scope, node)? {
            return Ok(vec![Piece::Class(owner), text(format!(".{name}"))]);
        }
        bail!(
            "{}: cannot work out the value of {}",
            self.at(scope, node),
            self.source_text(scope, node)
        )
    }

    /// Finds the type that declares the field an expression names.
    fn find_field(&self, scope: &Scope, node: Node) -> Result<Option<(ClassName, String)>> {
        let name = match node.kind() {
            "identifier" => self.source_text(scope, node),
            "field_access" => {
                let object = node
                    .child_by_field_name("object")
                    .context("a bad field access")?;
                if contains_other(object, &["identifier", "field_access", "."]) {
                    return Ok(None);
                }
                let owner = dotted(object, &self.units[scope.unit].source.text);
                let field = field_text(node, "field", &self.units[scope.unit].source.text);
                let Some(Piece::Class(owner)) = self.resolve_dotted(scope, &owner)? else {
                    return Ok(None);
                };
                return Ok(self
                    .field_owner(&owner, &field)?
                    .map(|owner| (owner, field)));
            }
            _ => return Ok(None),
        };
        let mut next = scope.ty;
        while let Some(id) = next {
            if let Some(owner) = self.field_owner(&self.types[id].name, name)? {
                return Ok(Some((owner, name.to_owned())));
            }
            next = self.types[id].outer;
        }
        let unit = &self.units[scope.unit];
        let single = unit
            .static_imports
            .iter()
            .filter(|(_, member)| member == name);
        for class in single.map(|(class, _)| class).chain(&unit.static_wildcards) {
            if let Some(class) = self.resolve_canonical(class)?
                && let Some(owner) = self.field_owner(&class, name)?
            {
                return Ok(Some((owner, name.to_owned())));
            }
        }
        Ok(None)
    }

    fn field_owner(&self, class: &ClassName, field: &str) -> Result<Option<ClassName>> {
        let mut queue = vec![class.clone()];
        let mut seen = HashSet::new();
        while let Some(class) = queue.pop() {
            let declared = match self.find(&class) {
                Some(id) => self.field_node(id, field).is_some(),
                None => self
                    .library
                    .get(&class.binary())?
                    .is_some_and(|class| class.fields.contains_key(field)),
            };
            if declared {
                return Ok(Some(class));
            }
            if seen.insert(class.clone()) {
                queue.extend(self.super_names(&class)?);
            }
        }
        Ok(None)
    }

    /// The declaration of a field or enum constant, and its declarator.
    pub fn field_node(&self, ty: TypeId, field: &str) -> Option<(Node<'a>, Node<'a>)> {
        let text = &self.units[self.types[ty].unit].source.text;
        for member in members(self.types[ty].node) {
            if member.kind() == "enum_constant" && field_text(member, "name", text) == field {
                return Some((member, member));
            }
            for declarator in declarators(member) {
                if field_text(declarator, "name", text) == field {
                    return Some((member, declarator));
                }
            }
        }
        None
    }

    /// The value of a field, if it is a compile-time constant.
    pub fn field_value(
        &self,
        ty: TypeId,
        declaration: Node,
        declarator: Node,
    ) -> Result<Option<Const>> {
        let implicit = matches!(self.types[ty].kind, Kind::Interface | Kind::Annotation);
        if !implicit && !modifiers(declaration).contains(&"final") {
            return Ok(None);
        }
        let (Some(kind), Some(value)) = (
            declaration.child_by_field_name("type"),
            declarator.child_by_field_name("value"),
        ) else {
            return Ok(None);
        };
        if declarator.child_by_field_name("dimensions").is_some() {
            return Ok(None);
        }
        let scope = self.body_scope(ty);
        let Some(kind) = self.constant_type(&scope, kind)? else {
            return Ok(None);
        };
        if !self.evaluating.borrow_mut().insert(value.id()) {
            return Ok(None);
        }
        let result = self.evaluate(&scope, value);
        self.evaluating.borrow_mut().remove(&value.id());
        Ok(result?.and_then(|value| value.convert(kind)))
    }

    /// The type's keyword, or `String`, if constants can have that type.
    fn constant_type(&self, scope: &Scope, node: Node) -> Result<Option<&'a str>> {
        Ok(match node.kind() {
            "integral_type" | "floating_point_type" | "boolean_type" => {
                Some(self.source_text(scope, node))
            }
            "type_identifier" | "scoped_type_identifier" => {
                match self.resolve_type(scope, node)?.as_slice() {
                    [Piece::Class(class)] if class.is("java.lang.String") => Some("String"),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    /// Evaluates a constant expression. `None` means that it isn't one.
    fn evaluate(&self, scope: &Scope, node: Node) -> Result<Option<Const>> {
        let part = |name| match node.child_by_field_name(name) {
            Some(part) => self.evaluate(scope, part),
            None => Ok(None),
        };
        let operator = || field_text(node, "operator", &self.units[scope.unit].source.text);
        Ok(match node.kind() {
            "parenthesized_expression" => {
                let inner = children(node)
                    .into_iter()
                    .find(|n| n.is_named() && !is_comment(*n));
                match inner {
                    Some(inner) => self.evaluate(scope, inner)?,
                    None => None,
                }
            }
            "unary_expression" => part("operand")?.and_then(|value| value.unary(&operator())),
            "binary_expression" => match (part("left")?, part("right")?) {
                (Some(left), Some(right)) => left.binary(&operator(), &right),
                _ => None,
            },
            "ternary_expression" => {
                match (
                    part("condition")?,
                    part("consequence")?,
                    part("alternative")?,
                ) {
                    (Some(Const::Bool(condition)), Some(yes), Some(no)) => {
                        // Two numbers are first brought to a common type, as if added.
                        let common = match (&yes, &no) {
                            (Const::Str(_) | Const::Bool(_), _) => None,
                            _ if std::mem::discriminant(&yes) == std::mem::discriminant(&no) => {
                                None
                            }
                            _ => yes.binary("+", &no),
                        };
                        let value = if condition { yes } else { no };
                        match common {
                            Some(Const::Double(_)) => value.convert("double"),
                            Some(Const::Float(_)) => value.convert("float"),
                            Some(Const::Long(_)) => value.convert("long"),
                            _ => Some(value),
                        }
                    }
                    _ => None,
                }
            }
            "cast_expression" => {
                let kind = node.child_by_field_name("type").context("a bad cast")?;
                match (self.constant_type(scope, kind)?, part("value")?) {
                    (Some(kind), Some(value)) => value.convert(kind),
                    _ => None,
                }
            }
            "identifier" | "field_access" => {
                let Some((owner, field)) = self.find_field(scope, node)? else {
                    return Ok(None);
                };
                match self.find(&owner) {
                    Some(id) => match self.field_node(id, &field) {
                        Some((declaration, declarator)) => {
                            self.field_value(id, declaration, declarator)?
                        }
                        None => None,
                    },
                    None => self
                        .library
                        .get(&owner.binary())?
                        .and_then(|class| class.fields.get(&field)?.value.clone()),
                }
            }
            kind => parse_literal(kind, self.source_text(scope, node)),
        })
    }
}

/// The keywords in a declaration's modifiers.
pub fn modifiers<'a>(node: Node<'a>) -> Vec<&'a str> {
    let modifiers = child(node, "modifiers").map(children).unwrap_or_default();
    modifiers
        .into_iter()
        .filter(|n| !n.is_named())
        .map(|n| n.kind())
        .collect()
}

/// The nodes in a type's body, in declaration order.
pub fn members(node: Node) -> Vec<Node> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for member in children(body) {
        if member.kind() == "enum_body_declarations" {
            out.extend(children(member));
        } else {
            out.push(member);
        }
    }
    out.retain(|n| n.is_named() && !is_comment(*n));
    out
}

pub fn declarators(node: Node) -> Vec<Node> {
    if !matches!(node.kind(), "field_declaration" | "constant_declaration") {
        return Vec::new();
    }
    children(node)
        .into_iter()
        .filter(|n| n.kind() == "variable_declarator")
        .collect()
}

pub fn is_type(node: Node) -> bool {
    node.is_named()
        && !is_comment(node)
        && (node.kind().ends_with("type")
            || matches!(
                node.kind(),
                "type_identifier" | "scoped_type_identifier" | "wildcard"
            ))
}

/// The class a type refers to, ignoring annotations and type arguments.
pub fn class_of(pieces: &[Piece]) -> Option<ClassName> {
    match pieces.iter().find(|p| !matches!(p, Piece::Annotation(_)))? {
        Piece::Class(class) => Some(class.clone()),
        _ => None,
    }
}

fn contains(node: Node, kinds: &[&str]) -> bool {
    kinds.contains(&node.kind()) || children(node).into_iter().any(|n| contains(n, kinds))
}

fn contains_other(node: Node, kinds: &[&str]) -> bool {
    !kinds.contains(&node.kind()) || children(node).into_iter().any(|n| contains_other(n, kinds))
}

pub fn field_text(node: Node, field: &str, source: &str) -> String {
    node.child_by_field_name(field)
        .map(|n| source[n.byte_range()].to_owned())
        .unwrap_or_default()
}

/// A qualified name, without any spaces or comments inside it.
fn dotted(node: Node, source: &str) -> String {
    if node.child_count() == 0 {
        return if is_comment(node) {
            String::new()
        } else {
            source[node.byte_range()].to_owned()
        };
    }
    children(node)
        .into_iter()
        .map(|n| dotted(n, source))
        .collect()
}

fn type_params(node: Node, source: &str) -> Vec<String> {
    let Some(params) = node.child_by_field_name("type_parameters") else {
        return Vec::new();
    };
    children(params)
        .into_iter()
        .filter_map(|param| child(param, "type_identifier").or(child(param, "identifier")))
        .map(|name| source[name.byte_range()].to_owned())
        .collect()
}

/// The doc comment just before a declaration, without its indentation.
fn doc_comment(node: Node, source: &str) -> Option<String> {
    let mut previous = node.prev_sibling();
    while let Some(comment) = previous.filter(|n| is_comment(*n)) {
        let text = &source[comment.byte_range()];
        if text.starts_with("/**") && text != "/**/" {
            return Some(dedent(text, comment.start_position().column));
        }
        if text.starts_with("///") {
            // Markdown comments are a run of lines.
            let mut lines = vec![text.trim_end()];
            let mut row = comment.start_position().row;
            let mut above = comment.prev_sibling();
            while let Some(line) = above.filter(|n| {
                source[n.byte_range()].starts_with("///") && n.start_position().row + 1 == row
            }) {
                lines.insert(0, source[line.byte_range()].trim_end());
                row = line.start_position().row;
                above = line.prev_sibling();
            }
            return Some(lines.join("\n"));
        }
        previous = comment.prev_sibling();
    }
    None
}

fn dedent(comment: &str, column: usize) -> String {
    let mut lines = comment.lines();
    let first = lines.next().unwrap_or_default().trim_end().to_owned();
    let rest: Vec<&str> = lines.collect();
    let starred = rest.iter().all(|line| line.trim_start().starts_with('*'));
    rest.iter().fold(first, |out, line| {
        let line = line.trim_end();
        let line = if starred {
            format!(" {}", line.trim_start())
        } else {
            let indent = line.len() - line.trim_start().len();
            line[indent.min(column)..].to_owned()
        };
        out + "\n" + &line
    })
}
