//! What changes in annotations mean.

use std::collections::HashSet;

use super::{
    Changes, Comparison,
    Grade::{self, Break, Ok as Fine, Risk},
};
use crate::{
    model::{Annotation, Api, Member, MemberKind, Nullness, Ty, TypeModel},
    project::ClassName,
};

type Grades = (Grade, Grade);

/// What most annotations mean is up to the tools that read them, so only Java's own and the ones
/// about null have rules. `nullness` grades the latter, by where they are.
pub fn compare_annotations(
    before: &[Annotation],
    after: &[Annotation],
    nullness: impl Fn(&Annotation) -> Grades,
) -> Vec<(String, Grades)> {
    let mut changes = Vec::new();
    let mut change = |what: &str| changes.push((what.to_owned(), (Fine, Fine)));
    match (find(before, DEPRECATED), find(after, DEPRECATED)) {
        (None, Some(_)) => change("now deprecated"),
        (Some(_), None) => change("no longer deprecated"),
        (old, new) if old != new => change("deprecation changed"),
        _ => {}
    }

    let without = |annotations: &[Annotation], others: &[Annotation]| -> Vec<Annotation> {
        let is_changed =
            |a: &&Annotation| !has_own_rule(&a.name) && !others.iter().any(|b| a.is_same(b));
        annotations.iter().filter(is_changed).cloned().collect()
    };
    let removed = without(before, after);
    let mut added = without(after, before);
    let mut seen = HashSet::new();
    let mut change = |what: String, annotation: &Annotation, same_meaning: bool| {
        if seen.insert(what.clone()) {
            let grades = if same_meaning || HARMLESS.iter().any(|name| annotation.name.is(name)) {
                (Fine, Fine)
            } else if annotation.nullness().is_some() {
                nullness(annotation)
            } else {
                (Risk, Risk)
            };
            changes.push((what, grades));
        }
    };
    for old in removed {
        // Prefer the same place, in case there are several.
        let is_same = |new: &&Annotation| {
            (new.part, new.index) == (old.part, old.index)
                && (new.name.path == old.name.path || says_the_same(&old, new))
        };
        let new = added
            .iter()
            .filter(is_same)
            .min_by_key(|new| (new.position != old.position, new.name.path != old.name.path))
            .cloned();
        let place = place(&old);
        if let Some(new) = &new {
            added.retain(|a| !a.is_same(new));
            let what = if new.full == old.full {
                format!("moved {}{place}", old.short)
            } else if new.short == old.short {
                format!("changed {} to {}{place}", old.full, new.full)
            } else {
                format!("changed {} to {}{place}", old.short, new.short)
            };
            let same_meaning = new.position == old.position && says_the_same(&old, new);
            change(what, new, same_meaning);
        } else {
            change(format!("removed {}{place}", old.short), &old, false);
        }
    }
    for new in added {
        change(format!("added {}{}", new.short, place(&new)), &new, false);
    }
    changes
}

/// What these say about an annotation type decides how it can be used.
pub fn compare_meta_annotations(
    changes: &mut Changes,
    before: &[Annotation],
    after: &[Annotation],
) {
    let mut change = |what: &str, source, binary| changes.add(None, what, source, binary);
    let targets = |annotations| find(annotations, TARGET).map(targets);
    let (old, new) = (targets(before), targets(after));
    if old != new {
        if accepts_targets(old.as_deref(), new.as_deref()) {
            change("can be used in more places", Fine, Fine);
        } else {
            change("can be used in fewer places", Break, Fine);
        }
    }
    match (retention(before), retention(after)) {
        (2, 0 | 1) => change("is no longer available at run time", Risk, Risk),
        (0 | 1, 2) => change("is now available at run time", Fine, Fine),
        (1, 0) => change("is no longer kept in class files", Risk, Fine),
        (0, 1) => change("is now kept in class files", Fine, Fine),
        _ => {}
    }
    match (find(before, INHERITED), find(after, INHERITED)) {
        (Some(_), None) => change("is no longer inherited", Risk, Risk),
        (None, Some(_)) => change("is now inherited", Risk, Risk),
        _ => {}
    }
    match (find(before, REPEATABLE), find(after, REPEATABLE)) {
        (Some(_), None) => change("can no longer be repeated", Break, Fine),
        (None, Some(_)) => change("can now be repeated", Fine, Fine),
        (old, new) if old != new => change("is repeated in a different container", Risk, Risk),
        _ => {}
    }
}

impl Nullness {
    /// What is said about a member's type, or one of its parameters, as a whole.
    fn at(api: &Api, owner: &TypeModel, member: &Member, place: &Annotation) -> Self {
        let here = |a: &&Annotation| a.is_at(place);
        let stated = member
            .annotations
            .iter()
            .filter(here)
            .find_map(Annotation::nullness);
        let ty = match place.part {
            "parameters" => member.parameters.get(place.index),
            _ => Some(&member.ty),
        };
        // What a type variable stands for can be nullable.
        let is_open = matches!(ty, Some(Ty::Var(_)) | None);
        stated.unwrap_or(if !is_open && is_null_marked(api, owner, member) {
            Self::NonNull
        } else {
            Self::Unknown
        })
    }
}

/// Whether types without an annotation can't be null, according to JSpecify's rules.
fn is_null_marked(api: &Api, owner: &TypeModel, member: &Member) -> bool {
    let mark = |annotations: &[Annotation]| {
        if find(annotations, "org.jspecify.annotations.NullMarked").is_some() {
            Some(true)
        } else {
            find(annotations, "org.jspecify.annotations.NullUnmarked").map(|_| false)
        }
    };
    let mut name = owner.name.clone();
    let mut marked = mark(&member.annotations);
    while marked.is_none() && !name.path.is_empty() {
        marked = api.find(&name).and_then(|ty| mark(&ty.annotations));
        name.path.pop();
    }
    let package = || mark(&api.packages.get(&owner.name.package)?.annotations);
    let module = || api.modules.iter().find_map(|m| mark(&m.annotations));
    marked.or_else(package).or_else(module).unwrap_or(false)
}

impl Comparison<'_, '_> {
    /// Callers can be given less than they could before, or be asked for more.
    pub(super) fn nullness_grades(
        &self,
        before: &Member,
        after: &Member,
        place: &Annotation,
    ) -> Grades {
        // Older annotations before an array can mean the array, and newer ones its elements.
        let is_array = |member: &Member| {
            let ty = match place.part {
                "parameters" => member.parameters.get(place.index),
                _ => Some(&member.ty),
            };
            matches!(ty, Some(Ty::Array(_)))
        };
        let whole = place.position == 0 && matches!(place.part, "" | "parameters");
        if !whole || is_array(before) || is_array(after) {
            return (Risk, Risk);
        }
        let old = Nullness::at(self.old, self.before, before, place);
        let new = Nullness::at(self.new, self.after, after, place);
        if old == new {
            return (Fine, Fine);
        }
        let given = place.part.is_empty();
        let asked = !given || before.kind == MemberKind::Field && !before.is_final;
        if given && new < old || asked && new > old {
            (Risk, Risk)
        } else if self.is_overridable(before) {
            // It is the other way around for code that overrides the method.
            (Risk, Fine)
        } else {
            (Fine, Fine)
        }
    }
}

/// Whether both say that something can be null, or both that it can't.
fn says_the_same(a: &Annotation, b: &Annotation) -> bool {
    a.nullness().is_some() && a.nullness() == b.nullness()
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
        "parameters" => format!(" in parameter {}", annotation.parameter),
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
