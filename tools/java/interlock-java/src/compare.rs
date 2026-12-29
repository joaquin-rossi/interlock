//! Decides how the changes between two versions affect callers.

use std::{collections::HashSet, fmt};

use anyhow::Result;

use crate::{
    model::{Annotation, Api, Member, MemberKind, Ty, TypeModel, list},
    project::{Access, ClassName, Kind},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grade {
    /// Safe for callers.
    Ok,
    /// Can affect some callers.
    Risk,
    /// Breaks normal use.
    Break,
}

use Grade::{Break, Ok as Fine, Risk};

impl fmt::Display for Grade {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.pad(match self {
            Fine => "ok",
            Risk => "risk",
            Break => "break",
        })
    }
}

#[derive(Debug)]
pub struct Change {
    /// The type or package that changed.
    pub subject: String,
    pub description: String,
    /// The effect on callers who recompile, and on those who don't. Documentation has no grades.
    pub grades: Option<(Grade, Grade)>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub changes: Vec<Change>,
}

impl Report {
    pub fn is_breaking(&self) -> bool {
        self.changes
            .iter()
            .filter_map(|c| c.grades)
            .any(|(a, b)| a.max(b) == Break)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.changes.is_empty() {
            return Ok(());
        }
        writeln!(f, "source  binary")?;
        let mut subject = "";
        for change in &self.changes {
            if change.subject != subject {
                subject = &change.subject;
                writeln!(f, "\n{subject}")?;
            }
            match change.grades {
                Some((source, binary)) => write!(f, "{source:6}  {binary:6}")?,
                None => write!(f, "{:6}  {:6}", "-", "-")?,
            }
            writeln!(f, "  {}", change.description)?;
        }
        Ok(())
    }
}

pub fn compare(old: &Api, new: &Api) -> Result<Report> {
    let mut report = Report::default();
    let mut packages: Vec<&String> = old
        .package_docs
        .keys()
        .chain(new.package_docs.keys())
        .collect();
    packages.sort();
    packages.dedup();
    for package in packages {
        let exists = |api: &Api| api.types.iter().any(|ty| ty.name.package == *package);
        if old.package_docs.get(package) != new.package_docs.get(package)
            && exists(old)
            && exists(new)
        {
            report.changes.push(Change {
                subject: format!("package {package}"),
                description: "Javadoc changed".into(),
                grades: None,
            });
        }
    }

    for before in &old.types {
        let mut comparison = Comparison {
            old,
            new,
            before,
            after: before,
            changes: Vec::new(),
        };
        match new.find(&before.name) {
            Some(after) if after.visible || !before.visible => {
                comparison.after = after;
                comparison.compare_type()?;
            }
            // If it wasn't visible, the members that used it are reported instead.
            _ if !before.visible => {}
            // Its nested types are gone too, but saying so once is enough.
            _ if outer(old, before).is_some_and(|ty| !is_visible(new, &ty.name)) => {}
            Some(_) => comparison.change("is no longer public", Break, Break),
            None => comparison.change("removed", Break, Break),
        }
        let subject = before.name.to_string();
        report.changes.extend(
            comparison
                .changes
                .into_iter()
                .map(|(description, grades)| Change {
                    subject: subject.clone(),
                    description,
                    grades,
                }),
        );
    }
    for after in &new.types {
        let is_new = after.visible && !is_visible(old, &after.name);
        if is_new && outer(new, after).is_none_or(|ty| is_visible(old, &ty.name)) {
            report.changes.push(Change {
                subject: after.name.to_string(),
                description: "added".into(),
                grades: Some((Fine, Fine)),
            });
        }
    }
    Ok(report)
}

fn is_visible(api: &Api, name: &ClassName) -> bool {
    api.find(name).is_some_and(|ty| ty.visible)
}

fn outer<'a>(api: &'a Api, ty: &TypeModel) -> Option<&'a TypeModel> {
    let mut name = ty.name.clone();
    name.path.pop();
    api.find(&name).map(|ty| &**ty)
}

struct Comparison<'a, 'l> {
    old: &'a Api<'l>,
    new: &'a Api<'l>,
    before: &'a TypeModel,
    after: &'a TypeModel,
    changes: Vec<(String, Option<(Grade, Grade)>)>,
}

impl Comparison<'_, '_> {
    fn change(&mut self, description: impl Into<String>, source: Grade, binary: Grade) {
        self.changes
            .push((description.into(), Some((source, binary))));
    }

    fn compare_type(&mut self) -> Result<()> {
        let (before, after) = (self.before, self.after);
        self.compare_supertypes()?;
        if !before.visible {
            return Ok(());
        }
        if before.kind != after.kind {
            let description = format!("changed from {} to {}", kind(before), kind(after));
            let extended = before.extendable || before.is_interface();
            if before.is_interface() != after.is_interface() {
                self.change(description, if extended { Break } else { Risk }, Break);
            } else if before.kind == Kind::Class || before.is_interface() {
                // What callers lose is reported separately.
                self.change(description, Fine, Fine);
            } else {
                self.change(description, Risk, Risk);
            }
        }
        if before.access == Access::Public && after.access == Access::Protected {
            self.change("changed from public to protected", Break, Break);
        }
        let nested_classes = before.kind == Kind::Class && after.kind == Kind::Class;
        if nested_classes && before.name.path.len() > 1 && before.is_static != after.is_static {
            let description = if after.is_static {
                "became static"
            } else {
                "is no longer static"
            };
            self.change(description, Break, Break);
        }
        if before.extendable && !after.extendable {
            let what = if after.is_final || after.kind == Kind::Enum {
                "became final"
            } else if after.is_sealed {
                "became sealed"
            } else {
                "can no longer be extended"
            };
            self.change(what, Break, Break);
        }
        if self.old.is_functional(before)?
            && !self.new.is_functional(after)?
            && !after.is_sealed
            && after.is_interface()
            && !after.members.iter().any(|m| m.is_abstract)
        {
            self.change("can no longer be written as a lambda", Break, Fine);
        }
        if before.is_sealed && !after.is_sealed {
            self.change("is no longer sealed", Risk, Risk);
        }
        if before.is_sealed && after.is_sealed {
            for name in after
                .permits
                .iter()
                .filter(|name| !before.permits.contains(name))
            {
                let name = name.path.join(".");
                self.change(format!("permits a new subtype, {name}"), Risk, Risk);
            }
        }
        if !before.is_abstract && after.is_abstract && !before.is_interface() {
            let constructed = before
                .members
                .iter()
                .any(|m| m.kind == MemberKind::Constructor && m.access == Access::Public);
            let grade = if constructed { Break } else { Fine };
            self.change("became abstract", grade, grade);
        }
        if before.parameters.len() != after.parameters.len() {
            // Uses without arguments still compile, with a warning.
            let grade = if before.parameters.is_empty() {
                Risk
            } else {
                Break
            };
            self.change("number of type parameters changed", grade, Fine);
        } else if before.parameters != after.parameters {
            self.change("type parameter bounds changed", Risk, Fine);
        }
        self.compare_order();
        self.compare_annotations("", &before.annotations, &after.annotations);
        if before.doc != after.doc {
            self.changes.push(("Javadoc changed".into(), None));
        }
        self.compare_members()
    }

    fn compare_supertypes(&mut self) -> Result<()> {
        let (before, after) = (self.before, self.after);
        let old = self.old.supertypes(&before.name)?;
        let new = self.new.supertypes(&after.name)?;
        // These two follow from the kind of type, which is reported separately.
        let implied = |ty: &&Ty| match ty {
            Ty::Class(name, _) => name.is("java.lang.Record") || name.is("java.lang.Enum"),
            _ => false,
        };
        let name = |ty: &Ty| match ty {
            Ty::Class(name, _) if !implied(&ty) => Some(name.clone()),
            _ => None,
        };
        let mut lost: HashSet<ClassName> = HashSet::new();
        let mut gained: HashSet<ClassName> = HashSet::new();
        if before.kind != after.kind {
            for (api, types, parents) in
                [(self.old, &old, &mut lost), (self.new, &new, &mut gained)]
            {
                if let Some(Ty::Class(kind, _)) = types.iter().find(implied) {
                    parents.extend(api.supertypes(kind)?.iter().filter_map(name));
                }
            }
        }
        for ty in old.iter() {
            let Some(parent) = name(ty) else { continue };
            match new.iter().find(|ty| name(ty).as_ref() == Some(&parent)) {
                None => {
                    // Losing a parent also loses its parents. One line is enough.
                    if !lost.contains(&parent) {
                        self.change(format!("no longer a subtype of {ty}"), Break, Break);
                    }
                    let parents = self.old.supertypes(&parent)?;
                    lost.extend(parents.iter().filter_map(name));
                }
                Some(other) if ty != other && !lost.contains(&parent) => {
                    let was_raw = matches!(ty, Ty::Class(_, arguments) if arguments.is_empty());
                    let grade = if was_raw { Risk } else { Break };
                    self.change(format!("parent changed from {ty} to {other}"), grade, Fine);
                    let parents = self.old.supertypes(&parent)?;
                    lost.extend(parents.iter().filter_map(name));
                }
                Some(_) => {}
            }
        }
        if !before.visible {
            return Ok(());
        }
        for ty in new.iter() {
            let Some(parent) = name(ty) else { continue };
            if old.iter().any(|ty| name(ty).as_ref() == Some(&parent)) || gained.contains(&parent) {
                continue;
            }
            let mut parents = vec![parent.clone()];
            parents.extend(self.new.supertypes(&parent)?.iter().filter_map(name));
            let grades = if !before.extendable || !self.gains_members(&parents)? {
                (Fine, Fine)
            } else if self.needs_new_methods(&parents)? {
                (Break, Risk)
            } else {
                (Risk, Fine)
            };
            self.change(format!("became a subtype of {ty}"), grades.0, grades.1);
            gained.extend(parents);
        }
        Ok(())
    }

    /// Whether these new parents have anything that callers couldn't use before.
    fn gains_members(&self, parents: &[ClassName]) -> Result<bool> {
        for parent in parents {
            let Some(ty) = self.new.get(parent)? else {
                continue;
            };
            for member in ty.inheritable() {
                let own = self.before.members.iter().any(|m| {
                    m.name == member.name
                        && m.is_field() == member.is_field()
                        && m.erased_parameters == member.erased_parameters
                });
                if !own && self.old.inherited(&self.before.name, member)?.is_none() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether subclasses have to implement something from these new parents.
    fn needs_new_methods(&self, parents: &[ClassName]) -> Result<bool> {
        let mut had = self.old.abstract_methods(&self.before.name)?;
        for ty in self.old.supertypes(&self.before.name)?.iter() {
            if let Ty::Class(name, _) = ty {
                had.extend(self.old.abstract_methods(name)?);
            }
        }
        for parent in parents {
            for method in self.new.abstract_methods(parent)? {
                if !had.contains(&method) && !self.new.implements(&self.after.name, &method)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Enum constants and record components can be used by position.
    fn compare_order(&mut self) {
        let constants = |ty: &TypeModel| -> Vec<String> {
            let constants = ty
                .members
                .iter()
                .filter(|m| m.kind == MemberKind::EnumConstant);
            constants.map(|m| m.name.clone()).collect()
        };
        let moved = |old: &[String], new: &[String]| {
            let common = |a: &[String], b: &[String]| -> Vec<String> {
                a.iter().filter(|name| b.contains(name)).cloned().collect()
            };
            common(old, new) != common(new, old)
        };
        if moved(&constants(self.before), &constants(self.after)) {
            self.change("enum constants were reordered", Risk, Risk);
        }
        if moved(&self.before.components, &self.after.components) {
            self.change("record components were reordered", Risk, Risk);
        }
    }

    fn compare_members(&mut self) -> Result<()> {
        let (before, after) = (self.before, self.after);
        let mut matched = HashSet::new();
        let mut missing = Vec::new();
        for member in &before.members {
            let same = after.members.iter().position(|other| {
                other.is_field() == member.is_field()
                    && (other.kind == MemberKind::Constructor)
                        == (member.kind == MemberKind::Constructor)
                    && other.name == member.name
                    && other.erased_parameters == member.erased_parameters
            });
            match same {
                Some(index) => {
                    matched.insert(index);
                    self.compare_member(member, &after.members[index])?;
                }
                None => missing.push(member),
            }
        }
        for member in missing {
            let found = self.new.inherited(&after.name, member)?;
            // A class that isn't abstract lists its own implementations, so this isn't one.
            let concrete = !after.is_abstract && !after.is_interface();
            if let Some(found) = found.filter(|found| !(concrete && found.member.is_abstract)) {
                let description = format!("{}: now inherited from {}", member.label(), found.owner);
                self.change(description, Fine, Fine);
                self.compare_member(member, &found.member)?;
                continue;
            }
            // Perhaps the parameter types changed, in a way that still accepts the old arguments.
            let mut replacement = None;
            for (index, other) in after.members.iter().enumerate() {
                // An inherited method that was there before isn't a replacement, unless it is the
                // one that this method overrode.
                let inherited = self.old.inherited(&before.name, other)?;
                let is_new = inherited.is_none_or(|i| i.member.parameters == member.parameters);
                if is_new
                    && !matched.contains(&index)
                    && !member.is_field()
                    && other.kind == member.kind
                    && other.name == member.name
                    && other.parameters.len() == member.parameters.len()
                    && self.new.accepts(member, other)? != Some(false)
                {
                    replacement = Some(index);
                    break;
                }
            }
            if let Some(index) = replacement {
                matched.insert(index);
                self.compare_member(member, &after.members[index])?;
                continue;
            }
            // Saying that the class can't be extended any more covers these.
            let for_subclasses = member.access == Access::Protected
                || member.kind == MemberKind::Constructor && before.is_abstract;
            if for_subclasses && before.extendable && !after.extendable {
                continue;
            }
            // Compiled callers have their own copy of a constant.
            let binary = if member.is_field() && member.value.is_some() {
                Fine
            } else {
                Break
            };
            self.change(format!("{}: removed", member.label()), Break, binary);
        }
        for (index, member) in after.members.iter().enumerate() {
            if matched.contains(&index) {
                continue;
            }
            match self.old.inherited(&before.name, member)? {
                Some(found) => self.compare_member(&found.member, member)?,
                None => self.compare_added(member)?,
            }
        }
        Ok(())
    }

    fn compare_added(&mut self, member: &Member) -> Result<()> {
        let before = self.before;
        let extendable = before.extendable;
        let overloads = before.members.iter().any(|other| other.overlaps(member))
            || self.old.inherits_overload(&before.name, member)?;
        let (source, binary) = match member.kind {
            MemberKind::EnumConstant => (Risk, Risk),
            MemberKind::Field => (Fine, Fine),
            _ if before.kind == Kind::Annotation => {
                if member.value.is_some() {
                    (Fine, Fine)
                } else {
                    (Break, Risk)
                }
            }
            MemberKind::Method if extendable && member.is_abstract => (Break, Risk),
            // A subclass may already have a method that conflicts with it.
            MemberKind::Method if extendable && !(member.is_static && before.is_interface()) => {
                // So may another interface that the subclass implements.
                let fixed = member.is_final || member.is_static || before.is_interface();
                (Risk, if fixed { Risk } else { Fine })
            }
            // A call could now mean this one, or either one if an argument is null.
            _ if overloads => (Risk, Fine),
            _ => (Fine, Fine),
        };
        let what = if member.is_abstract && before.kind != Kind::Annotation {
            "added, abstract"
        } else {
            "added"
        };
        self.change(format!("{}: {what}", member.label()), source, binary);
        Ok(())
    }

    fn compare_member(&mut self, before: &Member, after: &Member) -> Result<()> {
        let label = before.label();
        // Changes that only matter to code that overrides the method.
        let overriders = if self.is_overridable(before) {
            Risk
        } else {
            Fine
        };
        if before.kind != after.kind {
            self.change(format!("{label}: changed to an ordinary field"), Risk, Risk);
        }
        // Overriding an inherited method keeps the old signature available.
        let links = self.new.links(&self.after.name, before)?;
        let (old, new) = (&before.ty, &after.ty);
        let binary = if links
            || before.erased_ty == after.erased_ty
            || before.is_field() && before.value.is_some()
        {
            Fine
        } else {
            Break
        };
        let what = if before.is_field() {
            "type"
        } else {
            "return type"
        };
        if old != new {
            let assignable = self.new.is_assignable(new, old, &after.variables)?;
            let source = if before.is_field() {
                match assignable {
                    Some(true) if before.is_final => Fine,
                    Some(true) | None => Risk,
                    Some(false) => Break,
                }
            } else if self.before.kind == Kind::Annotation {
                // A single value can still be given for an array, but not read from it.
                match new {
                    Ty::Array(element) if **element == *old => Risk,
                    _ => Break,
                }
            } else {
                match assignable {
                    _ if old.is_void() => overriders,
                    Some(true) => overriders,
                    None => Risk,
                    Some(false) => Break,
                }
            };
            let (old, new) = (old.to_string(), new.to_string());
            let description = if old == new {
                format!("{label}: {what} {old} now means something else")
            } else {
                format!("{label}: {what} changed from {old} to {new}")
            };
            self.change(description, source, binary);
        } else if binary == Break {
            // Such as when it moves to a generic parent, where the type is a variable.
            self.change(
                format!("{label}: compiled {what} changed to {}", after.erased_ty),
                Fine,
                Break,
            );
        }

        let same_erasure = before.erased_parameters == after.erased_parameters;
        let binary = if same_erasure || links { Fine } else { Break };
        if before.parameters != after.parameters {
            let source = match self.new.accepts(before, after)? {
                Some(true) => overriders,
                Some(false) => Break,
                None => Risk,
            };
            let (old, new) = (list(&before.parameters), list(&after.parameters));
            let description = if old == new {
                format!("{label}: parameters now mean something else")
            } else {
                format!("{label}: parameters changed to ({new})")
            };
            self.change(description, source, binary);
        } else if before.variables != after.variables {
            let what = if before.variables.len() == after.variables.len() {
                "the bounds of its type parameters changed"
            } else {
                "number of type parameters changed"
            };
            self.change(format!("{label}: {what}"), Risk, binary);
        } else if binary == Break {
            self.change(
                format!(
                    "{label}: compiled parameters changed to ({})",
                    list(&after.erased_parameters)
                ),
                Fine,
                Break,
            );
        }

        self.compare_modifiers(&label, before, after);
        self.compare_throws(&label, before, after, overriders)?;
        self.compare_values(&label, before, after);
        if !before.compiled && !after.compiled {
            if !before.is_field()
                && before.parameters == after.parameters
                && before.parameter_names != after.parameter_names
            {
                self.change(format!("{label}: parameters renamed"), Fine, Fine);
            }
            self.compare_annotations(
                &format!("{label}: "),
                &before.annotations,
                &after.annotations,
            );
            if before.doc != after.doc {
                self.changes
                    .push((format!("{label}: Javadoc changed"), None));
            }
        }
        Ok(())
    }

    /// `prefix` says what has the annotations. What most annotations mean is up to the tools that
    /// read them, so only Java's own have rules.
    fn compare_annotations(&mut self, prefix: &str, before: &[Annotation], after: &[Annotation]) {
        match (find(before, DEPRECATED), find(after, DEPRECATED)) {
            (None, Some(_)) => self.change(format!("{prefix}now deprecated"), Fine, Fine),
            (Some(_), None) => self.change(format!("{prefix}no longer deprecated"), Fine, Fine),
            (old, new) if old != new => {
                self.change(format!("{prefix}deprecation changed"), Fine, Fine);
            }
            _ => {}
        }
        if prefix.is_empty() {
            self.compare_meta_annotations(before, after);
        }

        let without = |annotations: &[Annotation], others: &[Annotation]| -> Vec<Annotation> {
            let is_changed = |a: &&Annotation| !has_own_rule(&a.name) && !others.contains(a);
            annotations.iter().filter(is_changed).cloned().collect()
        };
        let removed = without(before, after);
        let mut added = without(after, before);
        let mut changes = Vec::new();
        for old in removed {
            // Prefer the same place, in case there are several.
            let is_same =
                |new: &&Annotation| new.part == old.part && new.name.path == old.name.path;
            let new = added
                .iter()
                .filter(is_same)
                .min_by_key(|new| (new.position != old.position, new.full != old.full))
                .cloned();
            let place = place(&old);
            let what = if let Some(new) = &new {
                added.retain(|a| a != new);
                if new.full == old.full {
                    format!("moved {}{place}", old.short)
                } else if new.short == old.short {
                    format!("changed {} to {}{place}", old.full, new.full)
                } else {
                    format!("changed {} to {}{place}", old.short, new.short)
                }
            } else {
                format!("removed {}{place}", old.short)
            };
            changes.push((what, new.unwrap_or(old).name));
        }
        for new in added {
            changes.push((format!("added {}{}", new.short, place(&new)), new.name));
        }
        let mut seen = HashSet::new();
        for (what, name) in changes {
            if seen.insert(what.clone()) {
                let harmless = HARMLESS.iter().any(|harmless| name.is(harmless));
                let grade = if harmless { Fine } else { Risk };
                self.change(format!("{prefix}{what}"), grade, grade);
            }
        }
    }

    /// What these say about an annotation type decides how it can be used.
    fn compare_meta_annotations(&mut self, before: &[Annotation], after: &[Annotation]) {
        let targets = |annotations| find(annotations, TARGET).map(targets);
        let (old, new) = (targets(before), targets(after));
        if old != new {
            if accepts_targets(old.as_deref(), new.as_deref()) {
                self.change("can be used in more places", Fine, Fine);
            } else {
                self.change("can be used in fewer places", Break, Fine);
            }
        }
        match (retention(before), retention(after)) {
            (2, 0 | 1) => self.change("is no longer available at run time", Risk, Risk),
            (0 | 1, 2) => self.change("is now available at run time", Fine, Fine),
            (1, 0) => self.change("is no longer kept in class files", Risk, Fine),
            (0, 1) => self.change("is now kept in class files", Fine, Fine),
            _ => {}
        }
        match (find(before, INHERITED), find(after, INHERITED)) {
            (Some(_), None) => self.change("is no longer inherited", Risk, Risk),
            (None, Some(_)) => self.change("is now inherited", Risk, Risk),
            _ => {}
        }
        match (find(before, REPEATABLE), find(after, REPEATABLE)) {
            (Some(_), None) => self.change("can no longer be repeated", Break, Fine),
            (None, Some(_)) => self.change("can now be repeated", Fine, Fine),
            (old, new) if old != new => {
                self.change("is repeated in a different container", Risk, Risk);
            }
            _ => {}
        }
    }

    fn is_overridable(&self, member: &Member) -> bool {
        self.before.extendable
            && member.kind == MemberKind::Method
            && !member.is_static
            && !member.is_final
    }

    fn compare_modifiers(&mut self, label: &str, before: &Member, after: &Member) {
        let overridable = self.is_overridable(before);
        let overriders = if overridable { Risk } else { Fine };
        if before.varargs && !after.varargs {
            self.change(
                format!("{label}: no longer accepts variable arguments"),
                Break,
                Fine,
            );
        } else if !before.varargs && after.varargs {
            self.change(
                format!("{label}: now accepts variable arguments"),
                Fine,
                Fine,
            );
        }
        match (before.access, after.access) {
            (Access::Public, Access::Protected) => {
                // Only subclasses can call the constructor of an abstract class.
                let unused = before.kind == MemberKind::Constructor && self.before.is_abstract;
                let grade = if unused { Fine } else { Break };
                self.change(
                    format!("{label}: changed from public to protected"),
                    grade,
                    grade,
                );
            }
            (Access::Protected, Access::Public) => {
                self.change(
                    format!("{label}: changed from protected to public"),
                    overriders,
                    Fine,
                );
            }
            _ => {}
        }
        if !before.is_static && after.is_static {
            self.change(format!("{label}: became static"), Risk, Break);
        } else if before.is_static && !after.is_static {
            self.change(format!("{label}: is no longer static"), Break, Break);
        }
        if !before.is_final && after.is_final {
            // Callers can assign to a field, but only subclasses can override a method.
            let grade = if before.is_field() || overridable {
                Break
            } else {
                Fine
            };
            self.change(format!("{label}: became final"), grade, grade);
        }
        if !before.is_abstract && after.is_abstract {
            let (source, binary) = if self.before.extendable {
                (Break, Risk)
            } else {
                (Fine, Fine)
            };
            self.change(format!("{label}: became abstract"), source, binary);
        }
    }

    fn compare_throws(
        &mut self,
        label: &str,
        before: &Member,
        after: &Member,
        overriders: Grade,
    ) -> Result<()> {
        let old = checked(self.old, &before.throws)?;
        let new = checked(self.new, &after.throws)?;
        for ty in new.iter().filter(|ty| !old.contains(ty)) {
            let mut covered = false;
            for other in &old {
                covered |= self.new.is_assignable(ty, other, &after.variables)? == Some(true);
            }
            // What a variable stands for depends on the caller.
            let grade = if matches!(ty, Ty::Var(_)) {
                Risk
            } else {
                Break
            };
            if !covered {
                self.change(format!("{label}: now throws {ty}"), grade, Fine);
            }
        }
        for ty in old.iter().filter(|ty| !new.contains(ty)) {
            // Catching it is still allowed if something related can be thrown.
            let mut allowed = is_general(ty);
            for other in &new {
                allowed |= self.new.is_assignable(other, ty, &after.variables)? != Some(false)
                    || self.new.is_assignable(ty, other, &before.variables)? != Some(false);
            }
            let grade = match ty {
                _ if allowed => overriders,
                Ty::Var(_) => Risk,
                _ => Break,
            };
            self.change(format!("{label}: no longer throws {ty}"), grade, Fine);
        }
        Ok(())
    }

    fn compare_values(&mut self, label: &str, before: &Member, after: &Member) {
        if before.value == after.value {
            return;
        }
        let show = |value: &Option<String>| value.clone().unwrap_or_default();
        let (old, new) = (show(&before.value), show(&after.value));
        if !before.is_field() {
            match (&before.value, &after.value) {
                (Some(_), None) => self.change(format!("{label}: default removed"), Break, Risk),
                (None, _) => self.change(format!("{label}: now has a default"), Fine, Fine),
                _ => self.change(
                    format!("{label}: default changed from {old} to {new}"),
                    Risk,
                    Risk,
                ),
            }
            return;
        }
        match (&before.value, &after.value) {
            (Some(_), None) => {
                self.change(format!("{label}: is no longer a constant"), Break, Risk);
            }
            (None, _) => self.change(format!("{label}: is now the constant {new}"), Fine, Fine),
            _ => self.change(
                format!("{label}: value changed from {old} to {new}"),
                Risk,
                Risk,
            ),
        }
    }
}

fn kind(ty: &TypeModel) -> &'static str {
    match ty.kind {
        Kind::Class => "a class",
        Kind::Interface => "an interface",
        Kind::Enum => "an enum",
        Kind::Record => "a record",
        Kind::Annotation => "an annotation",
    }
}

/// The exceptions that callers have to handle.
fn checked(api: &Api, throws: &[Ty]) -> Result<Vec<Ty>> {
    let mut out = Vec::new();
    for ty in throws {
        if !api.is_subclass(ty, "java.lang.RuntimeException")?
            && !api.is_subclass(ty, "java.lang.Error")?
        {
            out.push(ty.clone());
        }
    }
    Ok(out)
}

/// Exceptions that can be caught even when nothing throws them.
fn is_general(ty: &Ty) -> bool {
    matches!(ty, Ty::Class(name, _) if name.is("java.lang.Exception") || name.is("java.lang.Throwable"))
}

const DEPRECATED: &str = "java.lang.Deprecated";
const TARGET: &str = "java.lang.annotation.Target";
const RETENTION: &str = "java.lang.annotation.Retention";
const INHERITED: &str = "java.lang.annotation.Inherited";
const REPEATABLE: &str = "java.lang.annotation.Repeatable";

/// Annotations that callers don't notice. Whether an interface can still be written as a lambda is
/// checked without `@FunctionalInterface`.
const HARMLESS: [&str; 3] = [
    "java.lang.FunctionalInterface",
    "java.lang.SafeVarargs",
    "java.lang.annotation.Documented",
];

fn has_own_rule(name: &ClassName) -> bool {
    [DEPRECATED, TARGET, RETENTION, INHERITED, REPEATABLE]
        .iter()
        .any(|known| name.is(known))
}

fn find<'a>(annotations: &'a [Annotation], name: &str) -> Option<&'a str> {
    let annotation = annotations.iter().find(|a| a.name.is(name))?;
    Some(&annotation.full)
}

/// Where an annotation is, unless it is on the declaration itself.
fn place(annotation: &Annotation) -> String {
    match annotation.part {
        "" => String::new(),
        part => format!(" in the {part}"),
    }
}

/// How long an annotation is kept: 0 in the source, 1 in class files, 2 at run time.
fn retention(annotations: &[Annotation]) -> u8 {
    match find(annotations, RETENTION) {
        Some(retention) if retention.contains("RUNTIME") => 2,
        Some(retention) if retention.contains("SOURCE") => 0,
        _ => 1,
    }
}

/// The places in a `@Target` annotation, such as `METHOD`.
fn targets(annotation: &str) -> Vec<String> {
    let mut targets: Vec<String> = annotation
        .split("ElementType.")
        .skip(1)
        .map(|rest| {
            let end = rest.find(|c: char| !c.is_ascii_uppercase() && c != '_');
            rest[..end.unwrap_or(rest.len())].to_owned()
        })
        .collect();
    targets.sort();
    targets
}

/// Whether an annotation can still be used everywhere it could be. Without a `@Target` that is
/// on every declaration, but not on every use of a type.
fn accepts_targets(old: Option<&[String]>, new: Option<&[String]>) -> bool {
    let has = |targets: &[String], name: &str| targets.iter().any(|target| target == name);
    match (old, new) {
        (_, None) => !old.is_some_and(|old| has(old, "TYPE_USE")),
        (None, Some(_)) => false,
        (Some(old), Some(new)) => old.iter().all(|target| {
            has(new, target)
                || target == "ANNOTATION_TYPE" && has(new, "TYPE")
                || matches!(
                    target.as_str(),
                    "TYPE" | "ANNOTATION_TYPE" | "TYPE_PARAMETER"
                ) && has(new, "TYPE_USE")
        }),
    }
}
