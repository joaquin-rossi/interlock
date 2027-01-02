//! Whether data that one version of a class wrote can be read by the other.
//!
//! Callers who recompile have the same trouble as the others, so both get the same grade.

use anyhow::Result;

use super::{
    Comparison,
    Grade::{Break, Ok as Fine, Risk},
};
use crate::{
    model::{Api, Ty, TypeModel},
    project::Kind,
};

const VERSION: &str = "serialVersionUID";

impl Comparison<'_, '_> {
    pub(super) fn compare_serialization(&mut self) -> Result<()> {
        let is_serialized = |api: &Api, ty: &TypeModel, parent: &str| {
            let itself = Ty::Class(ty.name.clone(), Vec::new());
            Ok::<_, anyhow::Error>(ty.kind == Kind::Class && api.is_subclass(&itself, parent)?)
        };
        // Other changes that matter here are reported as a change of the class itself.
        for (api, ty) in [(self.old, self.before), (self.new, self.after)] {
            if !is_serialized(api, ty, "java.io.Serializable")? {
                return Ok(());
            }
        }
        let (old, new) = match (&self.before.serialized, &self.after.serialized) {
            (Some(old), Some(new)) => (old, new),
            (Some(_), None) => {
                self.member_change(VERSION, "removed", Break, Break);
                return Ok(());
            }
            (None, Some(_)) => {
                // It could be the number that Java worked out before.
                self.member_change(VERSION, "added", Risk, Risk);
                return Ok(());
            }
            (None, None) => return Ok(()),
        };
        if old.version != new.version {
            let what = format!("changed from {} to {}", old.version, new.version);
            self.member_change(VERSION, what, Break, Break);
            return Ok(());
        }
        let external = "java.io.Externalizable";
        if is_serialized(self.old, self.before, external)?
            != is_serialized(self.new, self.after, external)?
        {
            self.change("is serialized in a different way", Break, Break);
            return Ok(());
        }
        for (name, before) in &old.fields {
            let known = |c: &super::Change| {
                c.member.as_ref() == Some(name) && c.grades.is_some_and(|g| g.0 == Break)
            };
            if self.changes.list.iter().any(known) {
                continue;
            }
            let Some((_, after)) = new.fields.iter().find(|(other, _)| other == name) else {
                self.member_change(name, "is no longer serialized", Risk, Risk);
                continue;
            };
            if before == after {
                continue;
            }
            let grade = if matches!(before, Ty::Primitive(_)) || matches!(after, Ty::Primitive(_)) {
                Break
            } else if self.new.is_assignable(before, after, &[])? == Some(true) {
                Fine
            } else {
                // Java doesn't check type arguments, or anything until it sees the actual value.
                let (old, new) = (
                    self.new.erase_one(before, &[]),
                    self.new.erase_one(after, &[]),
                );
                let related = self.new.is_assignable(&old, &new, &[])? != Some(false)
                    || self.new.is_assignable(&new, &old, &[])? != Some(false);
                if related { Risk } else { Break }
            };
            let what = format!("serialized type changed from {before} to {after}");
            self.member_change(name, what, grade, grade);
        }
        for (name, _) in &new.fields {
            if !old.fields.iter().any(|(other, _)| other == name) {
                self.member_change(name, "is now serialized", Fine, Fine);
            }
        }
        Ok(())
    }
}
