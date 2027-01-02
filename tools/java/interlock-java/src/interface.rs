//! Works out what code outside a package can use.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use tree_sitter::Node;

use crate::project::{
    Access, ClassName, Kind, Piece, Pieces, Project, Scope, TypeId, child, children, class_of,
    declarators, is_type, members, modifiers, text, type_kind,
};

/// A declaration as it will be written.
pub struct Item {
    pub doc: Option<String>,
    pub annotations: Vec<Piece>,
    pub signature: Pieces,
    pub body: Body,
}

pub enum Body {
    /// An enum constant, separated from the next by a comma.
    Constant,
    /// A field, which can sit next to other fields without a blank line.
    Field,
    Method,
    Type {
        name: ClassName,
        items: Vec<Item>,
    },
}

pub struct Interface<'a> {
    project: &'a Project<'a>,
    pub visible: Vec<bool>,
    /// Types that code outside the package can extend, directly or through a subclass.
    pub extendable: Vec<bool>,
    /// Types that aren't visible themselves, but that a visible member uses.
    exposed: HashSet<TypeId>,
    /// The visible types that inherit from each type that isn't visible, through others like it.
    heirs: Vec<Vec<TypeId>>,
}

/// What the type variables of a package-private parent stand for.
type Substitution = HashMap<(String, Option<TypeId>), Pieces>;

/// What a type gets from its supertypes.
#[derive(Default)]
struct Inherited {
    class: Option<Pieces>,
    interfaces: Vec<Pieces>,
    items: Vec<Item>,
}

impl<'a> Interface<'a> {
    pub fn new(project: &'a Project<'a>) -> Result<Self> {
        let count = project.types.len();
        let mut subtypes = vec![Vec::new(); count];
        for id in 0..count {
            let supers = project.supers(id)?;
            for name in supers
                .class
                .iter()
                .chain(&supers.interfaces)
                .filter_map(|t| class_of(t))
            {
                if let Some(parent) = project.find(&name) {
                    subtypes[parent].push(id);
                }
            }
        }
        let mut interface = Self {
            project,
            visible: vec![false; count],
            extendable: vec![false; count],
            exposed: HashSet::new(),
            heirs: vec![Vec::new(); count],
        };
        // Each depends on the other through nested types, so repeat until nothing changes.
        loop {
            let mut changed = false;
            for id in 0..count {
                interface.heirs[id] = interface.find_heirs(id, &subtypes);
            }
            for id in 0..count {
                let visible = interface.is_visible(id);
                let extendable = visible && interface.is_directly_extendable(id)
                    || subtypes[id].iter().any(|sub| interface.extendable[*sub]);
                changed |= visible != interface.visible[id];
                changed |= extendable != interface.extendable[id];
                interface.visible[id] = visible;
                interface.extendable[id] = extendable;
            }
            if !changed {
                return Ok(interface);
            }
        }
    }

    fn is_visible(&self, id: TypeId) -> bool {
        let ty = &self.project.types[id];
        let access = self.project.access(ty.outer, ty.node);
        match ty.outer {
            None => access == Access::Public,
            Some(outer) => {
                self.visible[outer] && self.reaches(access, outer)
                    || self.heir(id).is_some() && !self.visible[outer]
            }
        }
    }

    /// The first visible type that inherits this nested type from one that isn't visible.
    fn heir(&self, id: TypeId) -> Option<TypeId> {
        let ty = &self.project.types[id];
        let outer = ty.outer.filter(|outer| !self.visible[*outer])?;
        let access = self.project.access(ty.outer, ty.node);
        let heirs = self.heirs[outer].iter().copied();
        heirs
            .filter(|heir| self.reaches(access, *heir))
            // It can have its own nested type with the same name.
            .find(|heir| {
                let own = self.project.types[*heir].name.member(ty.simple_name());
                self.project.find(&own).is_none()
            })
    }

    fn find_heirs(&self, id: TypeId, subtypes: &[Vec<TypeId>]) -> Vec<TypeId> {
        let mut heirs = Vec::new();
        let mut queue = vec![id];
        let mut seen = HashSet::new();
        while let Some(id) = queue.pop() {
            if self.visible[id] {
                // A type that itself goes by an inherited name can't give one to others, because
                // they could depend on each other.
                if self.has_visible_outers(id) {
                    heirs.push(id);
                }
            } else if seen.insert(id) {
                queue.extend(&subtypes[id]);
            }
        }
        heirs.sort_unstable();
        heirs.dedup();
        heirs
    }

    fn has_visible_outers(&self, id: TypeId) -> bool {
        let mut next = self.project.types[id].outer;
        while let Some(outer) = next {
            if !self.visible[outer] {
                return false;
            }
            next = self.project.types[outer].outer;
        }
        true
    }

    /// The name that callers have to use for a type.
    fn public_name(&self, name: &ClassName) -> ClassName {
        for depth in (2..=name.path.len()).rev() {
            let prefix = ClassName {
                package: name.package.clone(),
                path: name.path[..depth].to_vec(),
            };
            if let Some(id) = self.project.find(&prefix)
                && self.visible[id]
                && let Some(heir) = self.heir(id)
            {
                let mut public = self
                    .public_name(&self.project.types[heir].name)
                    .member(self.project.types[id].simple_name());
                public.path.extend_from_slice(&name.path[depth..]);
                return public;
            }
        }
        name.clone()
    }

    fn rename(&self, pieces: &mut [Piece]) {
        for piece in pieces {
            match piece {
                Piece::Class(name) => *name = self.public_name(name),
                Piece::Annotation(pieces) => self.rename(pieces),
                Piece::Text(_) | Piece::Var(..) => {}
            }
        }
    }

    /// Gives every type in these items the name that callers use.
    fn rename_items(&self, items: &mut [Item], within: Option<&ClassName>) {
        for item in items {
            self.rename(&mut item.annotations);
            self.rename(&mut item.signature);
            if let Body::Type { name, items } = &mut item.body {
                if let Some(within) = within {
                    *name = within.member(&name.path[name.path.len() - 1]);
                }
                let name = name.clone();
                self.rename_items(items, Some(&name));
            }
        }
    }

    /// Whether a member of `ty` with this access can be used from outside the package.
    fn reaches(&self, access: Access, ty: TypeId) -> bool {
        access == Access::Public || access == Access::Protected && self.extendable[ty]
    }

    fn is_directly_extendable(&self, id: TypeId) -> bool {
        let ty = &self.project.types[id];
        let modifiers = modifiers(ty.node);
        if modifiers.contains(&"final") || modifiers.contains(&"sealed") {
            return false;
        }
        match ty.kind {
            Kind::Interface => true,
            // Subclasses would have to implement something they can't see.
            Kind::Class if self.has_hidden_abstract_method(id) => false,
            Kind::Class => {
                let mut constructors = constructors(ty.node).peekable();
                constructors.peek().is_none() && !self.project.generated
                    || constructors
                        .any(|node| self.project.access(Some(id), node) >= Access::Protected)
            }
            _ => false,
        }
    }

    fn has_hidden_abstract_method(&self, id: TypeId) -> bool {
        let project = self.project;
        let mut implemented = HashSet::new();
        let mut next = Some(id);
        while let Some(id) = next {
            let node = project.types[id].node;
            if !modifiers(node).contains(&"abstract") {
                return false;
            }
            let methods = members(node);
            let methods = methods.iter().filter(|n| n.kind() == "method_declaration");
            for method in methods {
                let count = method.child_by_field_name("parameters").map_or(0, |n| {
                    let kinds = children(n).into_iter().map(|n| n.kind());
                    kinds.filter(|k| k.ends_with("_parameter")).count()
                });
                let key = (field_text_of(project, id, *method), count);
                if !modifiers(*method).contains(&"abstract") {
                    implemented.insert(key);
                } else if project.access(Some(id), *method) == Access::Package
                    && !implemented.contains(&key)
                {
                    return true;
                }
            }
            let supers = project.supers(id).ok();
            let parent = supers.and_then(|supers| supers.class.as_ref().and_then(|t| class_of(t)));
            next = parent.and_then(|name| project.find(&name));
        }
        false
    }

    /// Whether outsiders can call the constructors of a class, if their access allows it.
    fn has_usable_constructors(&self, id: TypeId) -> bool {
        !modifiers(self.project.types[id].node).contains(&"abstract")
            || !self.has_hidden_abstract_method(id)
    }

    fn is_type_visible(&self, name: &ClassName) -> bool {
        self.project.find(name).is_none_or(|id| self.visible[id])
    }

    /// Every listed top-level type, by package, in declaration order.
    pub fn packages(&mut self) -> Result<Vec<(String, Vec<Item>)>> {
        // Listing a type can expose others, so repeat until nothing changes.
        loop {
            let mut packages = self.list_packages()?;
            let before = self.exposed.len();
            for (_, items) in &packages {
                items.iter().for_each(|item| self.expose(item));
            }
            if self.exposed.len() == before {
                for (_, items) in &mut packages {
                    self.rename_items(items, None);
                }
                return Ok(packages);
            }
        }
    }

    fn list_packages(&mut self) -> Result<Vec<(String, Vec<Item>)>> {
        let mut packages: Vec<(String, Vec<Item>)> = Vec::new();
        for id in 0..self.project.types.len() {
            let ty = &self.project.types[id];
            if ty.outer.is_some() {
                continue;
            }
            let Some(item) = self.listed_item(id)? else {
                continue;
            };
            match packages
                .iter_mut()
                .find(|(name, _)| *name == ty.name.package)
            {
                Some((_, items)) => items.push(item),
                None => packages.push((ty.name.package.clone(), vec![item])),
            }
        }
        Ok(packages)
    }

    /// Finds the types an item uses that aren't visible.
    fn expose(&mut self, item: &Item) {
        for piece in &item.signature {
            if let Piece::Class(name) = piece
                && !self.is_type_visible(name)
            {
                let mut next = self.project.find(name);
                while let Some(id) = next.filter(|id| !self.visible[*id]) {
                    self.exposed.insert(id);
                    next = self.project.types[id].outer;
                }
            }
        }
        if let Body::Type { items, .. } = &item.body {
            items.iter().for_each(|item| self.expose(item));
        }
    }

    fn listed_item(&mut self, id: TypeId) -> Result<Option<Item>> {
        if self.visible[id] {
            self.type_item(id, false).map(Some)
        } else if self.exposed.contains(&id) {
            self.exposed_item(id).map(Some)
        } else {
            Ok(None)
        }
    }

    /// A type that isn't visible, but that a visible member uses. Callers can tell that it exists
    /// and use it as its parent types, so that is all that is listed.
    fn exposed_item(&mut self, id: TypeId) -> Result<Item> {
        let project = self.project;
        let ty = &project.types[id];
        let keyword = match ty.kind {
            Kind::Class | Kind::Record => "class",
            Kind::Interface => "interface",
            Kind::Enum => "enum",
            Kind::Annotation => "@interface",
        };
        let mut signature = vec![text(format!("{keyword} {}", ty.simple_name()))];
        signature.extend(self.type_parameters(&project.header_scope(id), ty.node)?);
        let mut parents = self.inherited(id)?;
        if ty.kind == Kind::Record {
            parents.class = Some(vec![Piece::Class(ClassName {
                package: "java.lang".into(),
                path: vec!["Record".into()],
            })]);
        }
        signature.extend(parent_clauses(ty.kind, parents.class, parents.interfaces));
        let mut items = Vec::new();
        for (nested, ty) in project.types.iter().enumerate() {
            if ty.outer == Some(id) && self.exposed.contains(&nested) {
                items.push(self.exposed_item(nested)?);
            }
        }
        Ok(Item {
            doc: None,
            annotations: Vec::new(),
            signature,
            body: Body::Type {
                name: ty.name.clone(),
                items,
            },
        })
    }

    /// `moved` is for a type nested in an interface that is listed in a class instead.
    fn type_item(&mut self, id: TypeId, moved: bool) -> Result<Item> {
        let project = self.project;
        let ty = &project.types[id];
        let scope = project.header_scope(id);
        let is_class = ty.kind == Kind::Class;
        let in_interface = ty.outer.is_some_and(|outer| self.is_interface(outer)) && !moved;

        let mut signature = Vec::new();
        let modifiers = modifiers(ty.node);
        let access = project.access(ty.outer, ty.node);
        if !in_interface {
            signature.push(text(if access == Access::Public {
                "public "
            } else {
                "protected "
            }));
        }
        for modifier in ["abstract", "static", "final", "sealed", "non-sealed"] {
            // These are implied by the kind of type, or by where it is nested.
            let implied = match modifier {
                "abstract" | "final" => !is_class,
                "static" => !is_class || in_interface,
                _ => false,
            };
            let present = modifiers.contains(&modifier) || modifier == "static" && moved;
            if present && !implied {
                signature.push(text(format!("{modifier} ")));
            }
        }
        let keyword = match ty.kind {
            Kind::Class => "class",
            Kind::Interface => "interface",
            Kind::Enum => "enum",
            Kind::Record => "record",
            Kind::Annotation => "@interface",
        };
        let name = ty.simple_name();
        signature.push(text(format!("{keyword} {name}")));
        signature.extend(self.type_parameters(&scope, ty.node)?);
        if ty.kind == Kind::Record {
            // Components are members, so unlike the rest of the header they can use inherited names.
            signature.extend(self.parameters(&project.body_scope(id), ty.node)?);
        }

        let mut items = self.member_items(id)?;
        let inherited = self.inherited(id)?;
        items.extend(inherited.items);
        signature.extend(parent_clauses(
            ty.kind,
            inherited.class,
            inherited.interfaces,
        ));
        if modifiers.contains(&"sealed") {
            let permits = self.permits(id)?;
            if !permits.is_empty() {
                signature.push(text(" permits "));
                signature.extend(join(permits));
            }
        }
        Ok(Item {
            doc: project.doc(id, ty.node),
            annotations: project.annotations(&scope, ty.node)?,
            signature,
            body: Body::Type {
                name: ty.name.clone(),
                items,
            },
        })
    }

    fn is_interface(&self, id: TypeId) -> bool {
        matches!(
            self.project.types[id].kind,
            Kind::Interface | Kind::Annotation
        )
    }

    /// The visible subtypes that a sealed type allows.
    fn permits(&self, id: TypeId) -> Result<Vec<Pieces>> {
        let project = self.project;
        let permits = match project.types[id].node.child_by_field_name("permits") {
            Some(clause) => project.type_list(&project.header_scope(id), clause)?,
            // Without a clause, it allows the subtypes in the same file.
            None => {
                let mut permits = Vec::new();
                for other in 0..project.types.len() {
                    let supers = project.supers(other)?;
                    if project.same_file(id, other)
                        && supers
                            .class
                            .iter()
                            .chain(&supers.interfaces)
                            .any(|t| class_of(t).as_ref() == Some(&project.types[id].name))
                    {
                        permits.push(vec![Piece::Class(project.types[other].name.clone())]);
                    }
                }
                permits
            }
        };
        let is_visible = |t: &Pieces| class_of(t).is_some_and(|name| self.is_type_visible(&name));
        Ok(permits.into_iter().filter(is_visible).collect())
    }

    /// The visible members that a type declares itself.
    fn member_items(&mut self, id: TypeId) -> Result<Vec<Item>> {
        let project = self.project;
        let ty = &project.types[id];
        let mut items = Vec::new();
        // Java adds a constructor to a class that doesn't have one. It is listed after the fields.
        let mut implicit = (ty.kind == Kind::Class && constructors(ty.node).next().is_none())
            .then(|| project.access(ty.outer, ty.node))
            .filter(|_| self.has_usable_constructors(id))
            .filter(|access| self.reaches(*access, id));
        for node in members(ty.node) {
            let is_field = matches!(node.kind(), "field_declaration" | "enum_constant");
            if !is_field && let Some(access) = implicit.take() {
                items.push(self.implicit_constructor(id, access));
            }
            if type_kind(node).is_some() {
                let name = field_text_of(project, id, node);
                let nested = project
                    .find(&ty.name.member(&name))
                    .context("a nested type")?;
                items.extend(self.listed_item(nested)?);
                continue;
            }
            items.extend(
                self.member_item(id, node, id)?
                    .into_iter()
                    .map(|(_, item)| item),
            );
            items.extend(self.serialization_items(id, node)?);
        }
        if let Some(access) = implicit {
            items.push(self.implicit_constructor(id, access));
        }
        Ok(items)
    }

    /// The parts of a field declaration that aren't visible, but that decide whether data written
    /// by one version of a class can be read by another.
    fn serialization_items(&self, id: TypeId, node: Node) -> Result<Vec<Item>> {
        let project = self.project;
        let mut out = Vec::new();
        let Some(fields) = self.serialized_fields(id)? else {
            return Ok(out);
        };
        let mut private = |signature: Pieces| {
            out.push(Item {
                doc: None,
                annotations: Vec::new(),
                signature: [vec![text("private ")], signature].concat(),
                body: Body::Field,
            });
        };
        let is_visible = self.reaches(project.access(Some(id), node), id);
        for declarator in declarators(node) {
            let name = field_text_of(project, id, declarator);
            if name == "serialVersionUID" {
                if !is_visible && let Some(value) = project.field_value(id, node, declarator)? {
                    let value = value.literal();
                    private(vec![text(format!("static final long {name} = {value}"))]);
                }
            } else if name == "serialPersistentFields" {
                // It lists the fields, which don't have to exist.
                for (name, ty) in &fields {
                    let is_visible = project.field_node(id, name).is_some_and(|(node, _)| {
                        self.reaches(project.access(Some(id), node), id)
                            && !modifiers(node).contains(&"static")
                    });
                    if !is_visible {
                        private([ty.clone(), vec![text(format!(" {name}"))]].concat());
                    }
                }
            } else if !is_visible
                && project.field_node(id, "serialPersistentFields").is_none()
                && let Some((_, ty)) = fields.iter().find(|(other, _)| *other == name)
            {
                private([ty.clone(), vec![text(format!(" {name}"))]].concat());
            }
        }
        Ok(out)
    }

    /// The fields that Java writes when it serializes a class, if the class declares a version.
    /// Without one, almost any change makes older data unreadable.
    fn serialized_fields(&self, id: TypeId) -> Result<Option<Vec<(String, Pieces)>>> {
        let project = self.project;
        let ty = &project.types[id];
        if ty.kind != Kind::Class {
            return Ok(None);
        }
        let Some((node, declarator)) = project.field_node(id, "serialVersionUID") else {
            return Ok(None);
        };
        if !modifiers(node).contains(&"static")
            || project.field_value(id, node, declarator)?.is_none()
            || !project.is_subtype(&ty.name, "java.io.Serializable")?
        {
            return Ok(None);
        }
        if project.is_subtype(&ty.name, "java.io.Externalizable")? || self.is_replaced(id)? {
            return Ok(Some(Vec::new()));
        }
        let scope = project.body_scope(id);
        let mut out = Vec::new();
        if let Some((_, declarator)) = project.field_node(id, "serialPersistentFields") {
            for field in find_all(declarator, "object_creation_expression") {
                let arguments = field.child_by_field_name("arguments").map(children);
                let arguments = arguments.unwrap_or_default();
                let mut arguments = arguments.iter().filter(|n| n.is_named());
                let (Some(name), Some(ty)) = (arguments.next(), arguments.next()) else {
                    continue;
                };
                let ty = if ty.kind() == "class_literal" {
                    let mut ty = project.annotation_value(&scope, *ty)?;
                    ty.pop();
                    ty
                } else if let Some(primitive) = primitive_type(project.source_text(&scope, *ty)) {
                    vec![text(primitive)]
                } else {
                    continue;
                };
                if let [Piece::Text(name)] = &project.annotation_value(&scope, *name)?[..] {
                    out.push((name.trim_matches('"').to_owned(), ty));
                }
            }
            return Ok(Some(out));
        }
        for node in members(ty.node) {
            let modifiers = modifiers(node);
            if modifiers.contains(&"static") || modifiers.contains(&"transient") {
                continue;
            }
            for declarator in declarators(node) {
                let kind = node.child_by_field_name("type");
                let kind = kind.context("a field without a type")?;
                let mut kind = project.resolve_type(&scope, kind)?;
                kind.extend(project.dimensions(&scope, declarator)?);
                kind.retain(|piece| !matches!(piece, Piece::Annotation(_)));
                out.push((field_text_of(project, id, declarator), kind));
            }
        }
        Ok(Some(out))
    }

    /// Whether another object is written instead, so the fields of this one don't matter.
    fn is_replaced(&self, id: TypeId) -> Result<bool> {
        let project = self.project;
        let mut next = Some(id);
        while let Some(parent) = next {
            let replaces = members(project.types[parent].node).into_iter().any(|node| {
                node.kind() == "method_declaration"
                    && field_text_of(project, parent, node) == "writeReplace"
                    && (parent == id || project.access(Some(parent), node) != Access::Private)
            });
            if replaces {
                return Ok(true);
            }
            let supers = project.supers(parent)?;
            let class = supers.class.as_ref().and_then(|ty| class_of(ty));
            next = class.and_then(|name| project.find(&name));
        }
        Ok(false)
    }

    fn implicit_constructor(&self, id: TypeId, access: Access) -> Item {
        let ty = &self.project.types[id];
        let access = if access == Access::Public {
            "public"
        } else {
            "protected"
        };
        Item {
            doc: None,
            annotations: Vec::new(),
            signature: vec![text(format!("{access} {}()", ty.simple_name()))],
            body: Body::Method,
        }
    }

    /// Items for one declaration in `owner`, as seen through `target`, with a key that is equal
    /// for members that override or hide each other.
    fn member_item(
        &self,
        owner: TypeId,
        node: Node,
        target: TypeId,
    ) -> Result<Vec<(String, Item)>> {
        let project = self.project;
        let access = project.access(Some(owner), node);
        if node.kind() != "enum_constant" && !self.reaches(access, target) {
            return Ok(Vec::new());
        }
        let name = field_text_of(project, owner, node);
        let scope = project.method_scope(owner, node);
        let annotations = project.annotations(&scope, node)?;
        let doc = project.doc(owner, node);
        let modifiers = modifiers(node);
        let access = if access == Access::Public {
            "public "
        } else {
            "protected "
        };
        let in_interface = self.is_interface(target);

        let mut signature = Vec::new();
        let (key, body) = match node.kind() {
            "enum_constant" => {
                signature.push(text(name.clone()));
                (name, Body::Constant)
            }
            "field_declaration" | "constant_declaration" => {
                let implicit = self.is_interface(owner);
                let mut prefix = String::new();
                let serialized = self.serialized_fields(target)?;
                if !in_interface {
                    prefix.push_str(access);
                    for modifier in ["static", "final"] {
                        if implicit || modifiers.contains(&modifier) {
                            prefix.push_str(modifier);
                            prefix.push(' ');
                        }
                    }
                }
                let kind = node
                    .child_by_field_name("type")
                    .context("a field without a type")?;
                let kind = project.resolve_type(&scope, kind)?;
                let mut items = Vec::new();
                for declarator in declarators(node) {
                    let name = field_text_of(project, owner, declarator);
                    let mut signature = vec![text(prefix.clone())];
                    if !implicit
                        && !modifiers.contains(&"static")
                        && let Some(serialized) = &serialized
                        && !(owner == target && serialized.iter().any(|(other, _)| *other == name))
                    {
                        signature.push(text("transient "));
                    }
                    signature.extend(kind.clone());
                    signature.extend(project.dimensions(&scope, declarator)?);
                    signature.push(text(format!(" {name}")));
                    if let Some(value) = project.field_value(owner, node, declarator)? {
                        signature.push(text(format!(" = {}", value.literal())));
                    }
                    let item = Item {
                        doc: doc.clone(),
                        annotations: annotations.clone(),
                        signature,
                        body: Body::Field,
                    };
                    items.push((name, item));
                }
                return Ok(items);
            }
            "annotation_type_element_declaration" => {
                let kind = node
                    .child_by_field_name("type")
                    .context("an element without a type")?;
                signature.extend(project.resolve_type(&scope, kind)?);
                signature.extend(project.dimensions(&scope, node)?);
                signature.push(text(format!(" {name}()")));
                if let Some(value) = node.child_by_field_name("value") {
                    signature.push(text(" default "));
                    signature.extend(project.annotation_value(&scope, value)?);
                }
                (format!("{name}()"), Body::Method)
            }
            "method_declaration" => {
                let parameters = self.parameters(&scope, node)?;
                let key = format!("{name}{}", self.erase_parameters(&scope, node)?);
                let is_accessor = project.types[owner].kind == Kind::Record
                    && parameters.len() == 1
                    && self.components(owner).contains(&name);
                if is_accessor && doc.is_none() && annotations.is_empty() {
                    // The record's header already says that it exists.
                    return Ok(Vec::new());
                }
                if !in_interface {
                    signature.push(text(access));
                }
                let has_body = node.child_by_field_name("body").is_some();
                for modifier in ["abstract", "static", "final", "default"] {
                    let written = match modifier {
                        "abstract" => !in_interface && !has_body && !is_native(&modifiers),
                        "default" => in_interface && modifiers.contains(&modifier),
                        "final" => modifiers.contains(&modifier) && self.is_class_open(target),
                        _ => modifiers.contains(&modifier),
                    };
                    if written {
                        signature.push(text(format!("{modifier} ")));
                    }
                }
                let type_parameters = self.type_parameters(&scope, node)?;
                if !type_parameters.is_empty() {
                    signature.extend(type_parameters);
                    signature.push(text(" "));
                }
                let kind = node
                    .child_by_field_name("type")
                    .context("a method without a type")?;
                signature.extend(project.resolve_type(&scope, kind)?);
                signature.extend(project.dimensions(&scope, node)?);
                signature.push(text(format!(" {name}")));
                signature.extend(parameters);
                signature.extend(self.throws(&scope, node)?);
                (key, Body::Method)
            }
            "constructor_declaration" | "compact_constructor_declaration" => {
                if !self.has_usable_constructors(owner) {
                    return Ok(Vec::new());
                }
                let ty = &project.types[owner];
                let compact = node.kind() == "compact_constructor_declaration";
                let canonical = ty.kind == Kind::Record
                    && (compact
                        || self.erase_parameters(&scope, node)?
                            == self.erase_parameters(&project.body_scope(owner), ty.node)?);
                if canonical && doc.is_none() && annotations.is_empty() {
                    return Ok(Vec::new());
                }
                signature.push(text(access));
                let type_parameters = self.type_parameters(&scope, node)?;
                if !type_parameters.is_empty() {
                    signature.extend(type_parameters);
                    signature.push(text(" "));
                }
                signature.push(text(name));
                signature.extend(if compact {
                    self.parameters(&project.body_scope(owner), ty.node)?
                } else {
                    self.parameters(&scope, node)?
                });
                signature.extend(self.throws(&scope, node)?);
                (String::new(), Body::Method)
            }
            // Initializer blocks.
            _ => return Ok(Vec::new()),
        };
        Ok(vec![(
            key,
            Item {
                doc,
                annotations,
                signature,
                body,
            },
        )])
    }

    /// Whether `final` on a method means anything to callers.
    fn is_class_open(&self, id: TypeId) -> bool {
        let ty = &self.project.types[id];
        ty.kind == Kind::Class && !modifiers(ty.node).contains(&"final")
    }

    fn components(&self, record: TypeId) -> Vec<String> {
        let node = self.project.types[record].node;
        let Some(parameters) = node.child_by_field_name("parameters") else {
            return Vec::new();
        };
        children(parameters)
            .into_iter()
            .filter(|n| n.kind() == "formal_parameter")
            .map(|n| field_text_of(self.project, record, n))
            .collect()
    }

    pub fn type_parameters(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        let Some(parameters) = node.child_by_field_name("type_parameters") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for parameter in children(parameters) {
            if parameter.kind() != "type_parameter" {
                continue;
            }
            out.push(text(if out.is_empty() { "<" } else { ", " }));
            for part in children(parameter) {
                if part.kind() == "type_bound" {
                    let bounds = children(part).into_iter().filter(|n| is_type(*n));
                    for (i, bound) in bounds.enumerate() {
                        out.push(text(if i == 0 { " extends " } else { " & " }));
                        out.extend(self.project.resolve_type(scope, bound)?);
                    }
                } else if part.is_named() && !part.kind().ends_with("comment") {
                    out.extend(self.project.resolve_type(scope, part)?);
                }
            }
        }
        out.push(text(">"));
        Ok(out)
    }

    /// The parameters of a method, or the components of a record.
    pub fn parameters(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        let mut out = vec![text("(")];
        for (kind, name, annotations) in self.parameter_types(scope, node)? {
            if out.len() > 1 {
                out.push(text(", "));
            }
            out.extend(annotations);
            out.extend(kind);
            out.push(text(format!(" {name}")));
        }
        if out.len() == 1 {
            return Ok(vec![text("()")]);
        }
        out.push(text(")"));
        Ok(out)
    }

    /// Each parameter's type, name and annotations.
    pub fn parameter_types(
        &self,
        scope: &Scope,
        node: Node,
    ) -> Result<Vec<(Pieces, String, Vec<Piece>)>> {
        let project = self.project;
        let mut out = Vec::new();
        let parameters = node
            .child_by_field_name("parameters")
            .context("no parameters")?;
        for parameter in children(parameters) {
            let annotations = || project.annotations(scope, parameter);
            match parameter.kind() {
                "formal_parameter" => {
                    let kind = parameter.child_by_field_name("type").context("no type")?;
                    let mut kind = project.resolve_type(scope, kind)?;
                    kind.extend(project.dimensions(scope, parameter)?);
                    let name = parameter.child_by_field_name("name").context("no name")?;
                    out.push((
                        kind,
                        project.source_text(scope, name).to_owned(),
                        annotations()?,
                    ));
                }
                "spread_parameter" => {
                    let kind = children(parameter).into_iter().find(|n| is_type(*n));
                    let mut kind = project.resolve_type(scope, kind.context("no type")?)?;
                    let mut dots = Vec::new();
                    for part in children(parameter) {
                        if part.kind().ends_with("annotation") {
                            dots.extend(project.annotation(scope, part)?);
                        }
                    }
                    if !dots.is_empty() {
                        kind.push(text(" "));
                        kind.extend(dots);
                    }
                    kind.push(text("..."));
                    let declarator = child(parameter, "variable_declarator").context("no name")?;
                    let name = declarator.child_by_field_name("name").context("no name")?;
                    out.push((
                        kind,
                        project.source_text(scope, name).to_owned(),
                        annotations()?,
                    ));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The parameter types as the JVM sees them, to compare signatures with.
    fn erase_parameters(&self, scope: &Scope, node: Node) -> Result<String> {
        let kinds = self.parameter_types(scope, node)?;
        let kinds: Vec<String> = kinds.iter().map(|(kind, ..)| erase(kind)).collect();
        Ok(format!("({})", kinds.join(",")))
    }

    pub fn throws(&self, scope: &Scope, node: Node) -> Result<Pieces> {
        let Some(throws) = child(node, "throws") else {
            return Ok(Vec::new());
        };
        let mut out = vec![text(" throws ")];
        out.extend(join(self.project.type_list(scope, throws)?));
        Ok(out)
    }

    /// Finds the visible supertypes, and the members that come from package-private ones.
    ///
    /// Callers can use those members but can't see where they come from, so they are listed as
    /// if the type had declared them.
    fn inherited(&mut self, id: TypeId) -> Result<Inherited> {
        let project = self.project;
        let mut keys = HashSet::new();
        for node in members(project.types[id].node) {
            if type_kind(node).is_none() {
                keys.extend(self.keys(id, node)?);
            }
        }
        let mut out = Inherited::default();
        self.inherit_from(id, id, &Substitution::new(), &mut keys, &mut out)?;
        Ok(out)
    }

    /// Keys for every declaration, even invisible ones, because they still hide others.
    fn keys(&self, owner: TypeId, node: Node) -> Result<Vec<String>> {
        let project = self.project;
        let name = || field_text_of(project, owner, node);
        Ok(match node.kind() {
            "method_declaration" => {
                let scope = project.method_scope(owner, node);
                vec![format!(
                    "{}{}",
                    name(),
                    self.erase_parameters(&scope, node)?
                )]
            }
            "enum_constant" => vec![name()],
            _ => declarators(node)
                .into_iter()
                .map(|n| field_text_of(project, owner, n))
                .collect(),
        })
    }

    fn inherit_from(
        &mut self,
        target: TypeId,
        parent: TypeId,
        substitution: &Substitution,
        keys: &mut HashSet<String>,
        out: &mut Inherited,
    ) -> Result<()> {
        let project = self.project;
        let supers = project.supers(parent)?;
        let classes = supers.class.iter().map(|ty| (ty, true));
        for (ty, is_class) in classes.chain(supers.interfaces.iter().map(|ty| (ty, false))) {
            let ty = substitute(ty, substitution);
            let name = class_of(&ty).context("a supertype that isn't a class")?;
            let hidden = project.find(&name).filter(|id| !self.visible[*id]);
            let Some(hidden) = hidden else {
                if is_class {
                    if !name.is("java.lang.Object") {
                        out.class = Some(ty);
                    }
                } else if !out.interfaces.contains(&ty) {
                    out.interfaces.push(ty);
                }
                continue;
            };
            let substitution = self.arguments(hidden, &ty)?;
            self.inherit_members(target, hidden, &substitution, keys, out)?;
            self.inherit_from(target, hidden, &substitution, keys, out)?;
        }
        Ok(())
    }

    fn inherit_members(
        &mut self,
        target: TypeId,
        hidden: TypeId,
        substitution: &Substitution,
        keys: &mut HashSet<String>,
        out: &mut Inherited,
    ) -> Result<()> {
        let project = self.project;
        let from_interface = self.is_interface(hidden);
        let target_modifiers = modifiers(project.types[target].node);
        let concrete = !self.is_interface(target) && !target_modifiers.contains(&"abstract");
        for node in members(project.types[hidden].node) {
            if type_kind(node).is_some() {
                let name = field_text_of(project, hidden, node);
                let access = project.access(Some(hidden), node);
                let own = project.types[target].name.member(&name);
                // Types that aren't nested in something hidden list these. See `find_heirs`.
                if self.has_visible_outers(target)
                    && self.reaches(access, target)
                    && project.find(&own).is_none()
                    && keys.insert(format!("type {name}"))
                {
                    let nested = project.find(&project.types[hidden].name.member(&name));
                    let moved = from_interface && !self.is_interface(target);
                    let mut item = self.type_item(nested.context("a nested type")?, moved)?;
                    substitute_item(&mut item, substitution);
                    out.items.push(item);
                }
                continue;
            }
            if node.kind().contains("constructor") {
                continue;
            }
            let method = node.kind() == "method_declaration";
            let modifiers = modifiers(node);
            if method && from_interface && modifiers.contains(&"static") {
                continue; // Static interface methods aren't inherited.
            }
            // A concrete class has to implement these somewhere, and is listed with that.
            let unimplemented = method
                && concrete
                && node.child_by_field_name("body").is_none()
                && !is_native(&modifiers);
            for (key, mut item) in self.member_item(hidden, node, target)? {
                let key = if method {
                    let scope = project.method_scope(hidden, node);
                    let kinds = self.parameter_types(&scope, node)?;
                    let kinds: Vec<String> = kinds
                        .iter()
                        .map(|(kind, ..)| erase(&substitute(kind, substitution)))
                        .collect();
                    let name = key.split('(').next().unwrap_or_default();
                    format!("{name}({})", kinds.join(","))
                } else {
                    key
                };
                if unimplemented || !keys.insert(key) {
                    continue;
                }
                substitute_item(&mut item, substitution);
                out.items.push(item);
            }
        }
        Ok(())
    }

    /// Matches a generic parent's type variables with the arguments it was given.
    fn arguments(&self, parent: TypeId, ty: &[Piece]) -> Result<Substitution> {
        let node = self.project.types[parent].node;
        let Some(parameters) = node.child_by_field_name("type_parameters") else {
            return Ok(Substitution::new());
        };
        let mut arguments = split_arguments(ty).into_iter();
        let mut out = Substitution::new();
        let scope = self.project.header_scope(parent);
        for parameter in children(parameters) {
            if parameter.kind() != "type_parameter" {
                continue;
            }
            let name = child(parameter, "type_identifier")
                .or(child(parameter, "identifier"))
                .context("a type parameter without a name")?;
            let name = self.project.source_text(&scope, name).to_owned();
            let argument = match arguments.next() {
                Some(argument) => argument,
                // Raw use of a generic type: the variable becomes its bound.
                None => {
                    let bound = child(parameter, "type_bound")
                        .and_then(|b| children(b).into_iter().find(|n| is_type(*n)));
                    let bound = match bound {
                        Some(bound) => self.project.resolve_type(&scope, bound)?,
                        None => Vec::new(),
                    };
                    let class = class_of(&bound).unwrap_or(ClassName {
                        package: "java.lang".into(),
                        path: vec!["Object".into()],
                    });
                    vec![Piece::Class(class)]
                }
            };
            out.insert((name, Some(parent)), argument);
        }
        Ok(out)
    }
}

/// `extends` and `implements`.
fn parent_clauses(kind: Kind, class: Option<Pieces>, interfaces: Vec<Pieces>) -> Pieces {
    let mut out = Vec::new();
    if let Some(class) = class {
        out.push(text(" extends "));
        out.extend(class);
    }
    if !interfaces.is_empty() {
        let is_interface = kind == Kind::Interface;
        out.push(text(if is_interface {
            " extends "
        } else {
            " implements "
        }));
        out.extend(join(interfaces));
    }
    out
}

fn find_all<'t>(node: Node<'t>, kind: &str) -> Vec<Node<'t>> {
    if node.kind() == kind {
        return vec![node];
    }
    let children = children(node).into_iter();
    children.flat_map(|n| find_all(n, kind)).collect()
}

/// The type that `Integer.TYPE` and others like it stand for.
fn primitive_type(expression: &str) -> Option<&'static str> {
    Some(match expression.strip_suffix(".TYPE")? {
        "Boolean" => "boolean",
        "Byte" => "byte",
        "Character" => "char",
        "Double" => "double",
        "Float" => "float",
        "Integer" => "int",
        "Long" => "long",
        "Short" => "short",
        _ => return None,
    })
}

fn is_native(modifiers: &[&str]) -> bool {
    modifiers.contains(&"native")
}

pub fn field_text_of(project: &Project, ty: TypeId, node: Node) -> String {
    node.child_by_field_name("name")
        .map(|n| project.text(ty, n).to_owned())
        .unwrap_or_default()
}

fn constructors(node: Node) -> impl Iterator<Item = Node> {
    members(node)
        .into_iter()
        .filter(|n| n.kind() == "constructor_declaration")
}

fn join(types: Vec<Pieces>) -> Pieces {
    let mut out = Vec::new();
    for ty in types {
        if !out.is_empty() {
            out.push(text(", "));
        }
        out.extend(ty);
    }
    out
}

fn substitute(pieces: &[Piece], substitution: &Substitution) -> Pieces {
    let mut out = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Var(name, owner) => match substitution.get(&(name.clone(), *owner)) {
                Some(argument) => out.extend(argument.clone()),
                None => out.push(piece.clone()),
            },
            _ => out.push(piece.clone()),
        }
    }
    out
}

fn substitute_item(item: &mut Item, substitution: &Substitution) {
    if let Body::Type { items, .. } = &mut item.body {
        items
            .iter_mut()
            .for_each(|item| substitute_item(item, substitution));
    }
    // A method's own variable can have the name of one that is about to appear next to it.
    let is_taken = |name: &str| {
        let mut pieces = substitution.values().flatten();
        pieces.any(|piece| matches!(piece, Piece::Var(other, Some(_)) if other == name))
    };
    for piece in &mut item.signature {
        if let Piece::Var(name, None) = piece
            && is_taken(name)
        {
            let base = name.clone();
            let mut number = 2;
            while is_taken(name) {
                *name = format!("{base}{number}");
                number += 1;
            }
        }
    }
    item.signature = substitute(&item.signature, substitution);
}

/// The type arguments of `Name<A, B>`.
fn split_arguments(ty: &[Piece]) -> Vec<Pieces> {
    let mut out: Vec<Pieces> = Vec::new();
    let mut depth = 0;
    for piece in ty {
        if let Piece::Text(token) = piece {
            match token.as_str() {
                "<" => {
                    depth += 1;
                    if depth == 1 {
                        out.push(Vec::new());
                        continue;
                    }
                }
                ">" => depth -= 1,
                ", " if depth == 1 => {
                    out.push(Vec::new());
                    continue;
                }
                _ => {}
            }
        }
        if depth > 0
            && let Some(last) = out.last_mut()
        {
            last.push(piece.clone());
        }
    }
    out
}

fn erase(ty: &[Piece]) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for piece in ty {
        match piece {
            Piece::Text(token) if token == "<" => depth += 1,
            Piece::Text(token) if token == ">" => depth -= 1,
            _ if depth > 0 => {}
            Piece::Text(token) if token == "..." => out.push_str("[]"),
            Piece::Text(token) => out.push_str(token),
            Piece::Class(name) => {
                out.push_str(&format!("{}.{}", name.package, name.path.join(".")));
            }
            // Overriding methods can rename their own type variables.
            Piece::Var(_, None) => out.push('?'),
            Piece::Var(name, Some(_)) => out.push_str(name),
            Piece::Annotation(_) => {}
        }
    }
    out
}
