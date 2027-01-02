//! What changes in a module's declaration mean for other modules.

use std::collections::HashSet;

use anyhow::Result;

use super::{
    Change, Changes,
    Grade::{Break, Ok as Fine, Risk},
    Report, compare_annotations,
};
use crate::model::{Api, ModuleModel};

pub fn compare(old: &Api, new: &Api, report: &mut Report) -> Result<()> {
    let find = |api: &'_ Api, name: &str| api.modules.iter().position(|m| m.name == name);
    for before in &old.modules {
        let mut changes = Changes::new(format!("module {}", before.name));
        match find(new, &before.name) {
            Some(after) => compare_module(old, new, before, &new.modules[after], &mut changes)?,
            None => changes.add(None, "removed", Break, Break),
        }
        report.changes.extend(changes.list);
    }
    for after in &new.modules {
        if find(old, &after.name).is_none() {
            // Without a declaration, other modules can use every package.
            let grade = if old.modules.is_empty() { Risk } else { Fine };
            report.changes.push(Change {
                subject: format!("module {}", after.name),
                member: None,
                description: "added".into(),
                grades: Some((grade, grade)),
            });
        }
    }
    Ok(())
}

fn compare_module(
    old: &Api,
    new: &Api,
    before: &ModuleModel,
    after: &ModuleModel,
    changes: &mut Changes,
) -> Result<()> {
    let has_package = |api: &Api, name: &str| api.types.iter().any(|ty| ty.name.package == name);
    for (package, to) in &before.exports {
        // If the package is gone, its types say so.
        let is_gone = has_package(old, package) && !has_package(new, package);
        if !is_gone && let Some(what) = lost(package, to, &after.exports) {
            changes.add(None, format!("no longer exports {what}"), Break, Break);
        }
    }
    for (package, to) in &after.exports {
        if let Some(what) = lost(package, to, &before.exports) {
            changes.add(None, format!("now exports {what}"), Fine, Fine);
        }
    }

    // Only reflection needs these.
    if before.is_open && !after.is_open {
        changes.add(None, "is no longer open", Risk, Risk);
    } else if !before.is_open && after.is_open {
        changes.add(None, "is now open", Fine, Fine);
    }
    for (package, to) in &before.opens {
        if !after.is_open
            && let Some(what) = lost(package, to, &after.opens)
        {
            changes.add(None, format!("no longer opens {what}"), Risk, Risk);
        }
    }
    for (package, to) in &after.opens {
        if !before.is_open
            && let Some(what) = lost(package, to, &before.opens)
        {
            changes.add(None, format!("now opens {what}"), Fine, Fine);
        }
    }

    // Users of a module get these too, directly or through each other.
    let (had, has) = (passed_on(old, before)?, passed_on(new, after)?);
    for (name, optional) in &before.requires {
        if !has.contains(name) {
            let what = format!("no longer requires transitive {name}");
            changes.add(None, what, Break, Break);
        } else if !optional && after.requires.contains(&(name.clone(), true)) {
            let what = format!("{name} is now optional at run time");
            changes.add(None, what, Risk, Risk);
        }
    }
    for (name, _) in &after.requires {
        if !had.contains(name) {
            let what = format!("now requires transitive {name}");
            changes.add(None, what, Fine, Fine);
        }
    }

    for (what, old, new) in [
        ("provides", &before.provides, &after.provides),
        ("uses", &before.uses, &after.uses),
    ] {
        for service in old.iter().filter(|service| !new.contains(service)) {
            changes.add(None, format!("no longer {what} {service}"), Risk, Risk);
        }
        for service in new.iter().filter(|service| !old.contains(service)) {
            changes.add(None, format!("now {what} {service}"), Fine, Fine);
        }
    }

    let annotations =
        compare_annotations(&before.annotations, &after.annotations, |_| (Risk, Risk));
    changes.extend(None, annotations);
    if before.doc != after.doc {
        changes.ungraded(None, "Javadoc changed");
    }
    Ok(())
}

/// What `others` doesn't have of a package that is available to some modules, or to all if there
/// are none.
fn lost(package: &str, to: &[String], others: &[(String, Vec<String>)]) -> Option<String> {
    let Some((_, other)) = others.iter().find(|(name, _)| name == package) else {
        return Some(if to.is_empty() {
            package.to_owned()
        } else {
            format!("{package} to {}", to.join(", "))
        });
    };
    if other.is_empty() {
        None
    } else if to.is_empty() {
        Some(format!("{package} to every module"))
    } else {
        let lost: Vec<&str> = to
            .iter()
            .filter(|name| !other.contains(name))
            .map(String::as_str)
            .collect();
        (!lost.is_empty()).then(|| format!("{package} to {}", lost.join(", ")))
    }
}

/// Every module that comes along with this one.
fn passed_on(api: &Api, module: &ModuleModel) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    let names = |module: &ModuleModel| -> Vec<String> {
        module
            .requires
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    };
    let mut queue = names(module);
    while let Some(name) = queue.pop() {
        if !found.insert(name.clone()) {
            continue;
        }
        if let Some(module) = api.modules.iter().find(|m| m.name == name) {
            queue.extend(names(module));
        } else if let Some(module) = api.library.module(&name)? {
            queue.extend(module.transitive.iter().cloned());
        }
    }
    Ok(found)
}
