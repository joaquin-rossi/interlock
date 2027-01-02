//! Reads library types from class files into the same form as `.ilock` files.

use anyhow::{Result, anyhow};
use java_signatures::{
    ArrayType, BaseType, ClassType, JavaType, ReferenceType, ResultType, ThrowsType, TypeArgument,
    TypeParameter, parse_class_signature, parse_field_signature, parse_method_signature,
};

use crate::{
    classes::{Class, Library, Method},
    model::{Member, MemberKind, Ty, TypeModel, Var, VarId},
    project::{Access, ClassName, Kind},
};

/// The type variables that a signature can mention, nearest first.
type Scope = Vec<(String, VarId)>;

pub fn read(library: &Library, name: &ClassName) -> Result<Option<TypeModel>> {
    let Some(class) = library.get(&name.binary())? else {
        return Ok(None);
    };
    let supers = || class.supers.iter().map(|name| raw(name)).collect();
    let mut scope = type_scope(library, name)?;
    let (parameters, mut supers): (_, Vec<Ty>) = match &class.signature {
        Some(signature) => {
            let signature = parse_class_signature(signature).map_err(|e| anyhow!("{e:?}"))?;
            let supers = std::iter::once(&signature.super_class).chain(&signature.super_ifaces);
            (
                bounds(&signature.type_params, &scope),
                supers.map(|ty| class_type(ty, &scope)).collect(),
            )
        }
        None => (Vec::new(), supers()),
    };
    // Object comes last, because an interface's other parents are nearer.
    supers.sort_by_key(|ty| *ty == Ty::class("java.lang.Object"));

    let mut members = Vec::new();
    for (name, field) in &class.fields {
        if field.access < Access::Protected {
            continue;
        }
        let erased = Ty::from_descriptor(&field.descriptor);
        let ty = match &field.signature {
            Some(signature) => {
                let signature = parse_field_signature(signature).map_err(|e| anyhow!("{e:?}"))?;
                reference(&signature.0, &scope)
            }
            None => erased.clone(),
        };
        members.push(Member {
            erased_ty: erased,
            access: field.access,
            is_static: field.is_static,
            is_final: field.is_final,
            value: field.value.as_ref().map(|value| value.literal()),
            compiled: true,
            ..Member::new(MemberKind::Field, name.clone(), ty)
        });
    }
    for method in &class.methods {
        members.push(read_method(&class, method, &mut scope)?);
    }
    let is = |parent: &str| class.supers.iter().any(|name| name == parent);
    let kind = match class.is_interface {
        true if is("java/lang/annotation/Annotation") => Kind::Annotation,
        true => Kind::Interface,
        false if is("java/lang/Enum") => Kind::Enum,
        false if is("java/lang/Record") => Kind::Record,
        false => Kind::Class,
    };
    Ok(Some(TypeModel {
        name: name.clone(),
        kind,
        visible: class.public,
        extendable: !class.is_final,
        access: Access::Public,
        is_abstract: class.is_abstract,
        is_static: true,
        is_final: class.is_final,
        is_sealed: false,
        parameters,
        supers,
        permits: Vec::new(),
        components: Vec::new(),
        members,
        doc: None,
        annotations: Vec::new(),
        serialized: None,
    }))
}

fn read_method(class: &Class, method: &Method, scope: &mut Scope) -> Result<Member> {
    let types = |types: &[String]| types.iter().map(|ty| Ty::from_descriptor(ty)).collect();
    let erased_parameters: Vec<Ty> = types(&method.parameters);
    let erased_ty = Ty::from_descriptor(&method.returns);
    let mut member = Member {
        parameters: erased_parameters.clone(),
        erased_parameters,
        throws: method.throws.iter().map(|name| raw(name)).collect(),
        varargs: method.varargs,
        access: method.access,
        is_static: method.is_static,
        is_final: method.is_final,
        is_abstract: method.is_abstract,
        compiled: true,
        synthetic: method.synthetic,
        ..Member::new(
            if method.name == "<init>" {
                MemberKind::Constructor
            } else {
                MemberKind::Method
            },
            method.name.clone(),
            erased_ty,
        )
    };
    if let Some(signature) = &method.signature {
        let signature = parse_method_signature(signature).map_err(|e| anyhow!("{e:?}"))?;
        let own = signature.type_params.iter().enumerate();
        let own: Scope = own
            .map(|(i, parameter)| (parameter.name.to_owned(), VarId::Method(i)))
            .collect();
        let count = own.len();
        scope.splice(0..0, own);
        member.variables = bounds(&signature.type_params, scope);
        // Constructors can have parameters that the signature leaves out.
        if signature.parameters.len() == member.parameters.len() {
            member.parameters = signature
                .parameters
                .iter()
                .map(|ty| java_type(ty, scope))
                .collect();
        }
        if let ResultType::ValueType(ty) = &signature.result {
            member.ty = java_type(ty, scope);
        }
        if !signature.throws.is_empty() {
            member.throws = signature
                .throws
                .iter()
                .map(|ty| match ty {
                    ThrowsType::ClassType(ty) => class_type(ty, scope),
                    ThrowsType::TypeVariable(name) => variable(name, scope),
                })
                .collect();
        }
        scope.drain(..count);
    }
    if class.is_interface && member.is_object_method() {
        member.is_abstract = false;
    }
    Ok(member)
}

/// The variables of a type, and of the types it is nested in.
fn type_scope(library: &Library, name: &ClassName) -> Result<Scope> {
    let mut scope = Scope::new();
    let mut name = name.clone();
    while !name.path.is_empty() {
        if let Some(class) = library.get(&name.binary())?
            && let Some(signature) = &class.signature
        {
            let signature = parse_class_signature(signature).map_err(|e| anyhow!("{e:?}"))?;
            for (i, parameter) in signature.type_params.iter().enumerate() {
                scope.push((parameter.name.to_owned(), VarId::Type(name.clone(), i)));
            }
        }
        name.path.pop();
    }
    Ok(scope)
}

fn bounds(parameters: &[TypeParameter], scope: &Scope) -> Vec<Vec<Ty>> {
    parameters
        .iter()
        .map(|parameter| {
            let bounds = parameter.class_bound.iter().chain(&parameter.iface_bounds);
            bounds.map(|ty| reference(ty, scope)).collect()
        })
        .collect()
}

/// A class without type arguments.
fn raw(name: &str) -> Ty {
    Ty::Class(ClassName::from_binary(name), Vec::new())
}

fn class_type(ty: &ClassType, scope: &Scope) -> Ty {
    let mut name = ClassName::from_binary(ty.base.name);
    for nested in &ty.nested {
        name.path.extend(nested.name.split('$').map(str::to_owned));
    }
    let last = ty.nested.last().unwrap_or(&ty.base);
    let arguments = last.type_args.iter().map(|argument| match argument {
        TypeArgument::Unbounded => Ty::Any,
        TypeArgument::Default(ty) => reference(ty, scope),
        TypeArgument::Extends(ty) => Ty::Extends(Box::new(reference(ty, scope))),
        TypeArgument::Super(ty) => Ty::Super(Box::new(reference(ty, scope))),
    });
    Ty::Class(name, arguments.collect())
}

fn reference(ty: &ReferenceType, scope: &Scope) -> Ty {
    match ty {
        ReferenceType::Class(ty) => class_type(ty, scope),
        ReferenceType::Variable(name) => variable(name, scope),
        ReferenceType::Array(array) => {
            let ArrayType { dimension, ty } = &**array;
            (0..*dimension).fold(java_type(ty, scope), |ty, _| Ty::Array(Box::new(ty)))
        }
    }
}

fn variable(name: &str, scope: &Scope) -> Ty {
    match scope.iter().find(|(other, _)| other == name) {
        Some((name, id)) => Ty::Var(Var {
            id: id.clone(),
            name: name.clone(),
        }),
        // Declared by a method that contains the class, so nothing else can name it.
        None => Ty::class("java.lang.Object"),
    }
}

fn java_type(ty: &JavaType, scope: &Scope) -> Ty {
    let name = match ty {
        JavaType::Reference(ty) => return reference(ty, scope),
        JavaType::Base(base) => match base {
            BaseType::Byte => "byte",
            BaseType::Char => "char",
            BaseType::Double => "double",
            BaseType::Float => "float",
            BaseType::Int => "int",
            BaseType::Long => "long",
            BaseType::Short => "short",
            BaseType::Boolean => "boolean",
        },
    };
    Ty::Primitive(name.into())
}
