//! What `.ilock` files say, in a form that can be compared between versions.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fmt,
    path::Path,
    rc::Rc,
};

use anyhow::{Context, Result, bail};
use tree_sitter::Node;

use crate::{
    SUFFIX,
    classes::Library,
    compiled,
    interface::{Interface, field_text_of},
    project::{
        Access, ClassName, Directive, Header, Kind, ModuleDeclaration, Piece, Project, Scope,
        TypeId, child, children, declarators, is_type, members, modifiers, read_sources, type_kind,
    },
};

/// The position of a type variable in the list that declares it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum VarId {
    Type(ClassName, usize),
    /// Declared by a method. Its callers choose what it stands for.
    Method(usize),
    /// Declared by a method, but seen by a caller that is generic in the same way, so the choice
    /// has already been made.
    Chosen(usize),
}

/// A type variable. Its name doesn't matter, only which one it is.
#[derive(Debug, Clone, Eq)]
pub struct Var {
    pub id: VarId,
    pub name: String,
}

impl PartialEq for Var {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// What type variables stand for.
pub type Variables = HashMap<VarId, Ty>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    /// A primitive type, or `void`.
    Primitive(String),
    Var(Var),
    Class(ClassName, Vec<Ty>),
    Array(Box<Ty>),
    Any,
    Extends(Box<Ty>),
    Super(Box<Ty>),
}

impl Ty {
    pub fn class(name: &str) -> Self {
        let (package, class) = name.rsplit_once('.').expect("a package");
        Self::Class(ClassName::new(package, class), Vec::new())
    }

    pub fn is_void(&self) -> bool {
        matches!(self, Self::Primitive(name) if name == "void")
    }

    /// Whether it mentions a variable that a caller of the method chooses.
    fn is_open(&self) -> bool {
        match self {
            Self::Var(var) => matches!(var.id, VarId::Method(_)),
            Self::Class(_, arguments) => arguments.iter().any(Self::is_open),
            Self::Array(ty) | Self::Extends(ty) | Self::Super(ty) => ty.is_open(),
            Self::Primitive(_) | Self::Any => false,
        }
    }

    /// From a class file, such as `[Ljava/lang/String;`.
    pub fn from_descriptor(descriptor: &str) -> Self {
        if let Some(element) = descriptor.strip_prefix('[') {
            return Self::Array(Box::new(Self::from_descriptor(element)));
        }
        if let Some(class) = descriptor.strip_prefix('L') {
            return Self::Class(
                ClassName::from_binary(class.trim_end_matches(';')),
                Vec::new(),
            );
        }
        let name = match descriptor {
            "B" => "byte",
            "C" => "char",
            "D" => "double",
            "F" => "float",
            "I" => "int",
            "J" => "long",
            "S" => "short",
            "Z" => "boolean",
            _ => "void",
        };
        Self::Primitive(name.into())
    }

    pub fn substitute(&self, variables: &Variables) -> Self {
        let all = |types: &[Ty]| types.iter().map(|ty| ty.substitute(variables)).collect();
        let boxed = |ty: &Ty| Box::new(ty.substitute(variables));
        match self {
            Self::Var(var) => variables.get(&var.id).unwrap_or(self).clone(),
            Self::Class(name, arguments) => Self::Class(name.clone(), all(arguments)),
            Self::Array(element) => Self::Array(boxed(element)),
            Self::Extends(bound) => Self::Extends(boxed(bound)),
            Self::Super(bound) => Self::Super(boxed(bound)),
            Self::Primitive(_) | Self::Any => self.clone(),
        }
    }
}

/// Without packages, for messages.
impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Primitive(name) => write!(f, "{name}"),
            Self::Var(var) => write!(f, "{}", var.name),
            Self::Class(name, arguments) => {
                write!(f, "{}", name.path.join("."))?;
                if !arguments.is_empty() {
                    write!(f, "<{}>", list(arguments))?;
                }
                Ok(())
            }
            Self::Array(element) => write!(f, "{element}[]"),
            Self::Any => write!(f, "?"),
            Self::Extends(bound) => write!(f, "? extends {bound}"),
            Self::Super(bound) => write!(f, "? super {bound}"),
        }
    }
}

pub fn list(types: &[Ty]) -> String {
    types
        .iter()
        .map(Ty::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Field,
    EnumConstant,
    Method,
    Constructor,
}

#[derive(Debug, Clone)]
pub struct Annotation {
    /// What it is inside of, such as `parameters`, or empty if it is on the declaration itself.
    pub part: &'static str,
    /// Which of the parameters it is inside of, and its name.
    pub index: usize,
    pub parameter: String,
    /// Which piece of that part it comes before.
    pub position: usize,
    pub name: ClassName,
    pub short: String,
    /// The same as `short`, but with the package of each type.
    pub full: String,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub kind: MemberKind,
    pub name: String,
    pub parameters: Vec<Ty>,
    pub parameter_names: Vec<String>,
    /// What a method returns, or the type of a field.
    pub ty: Ty,
    /// The types that compiled callers refer to.
    pub erased_parameters: Vec<Ty>,
    pub erased_ty: Ty,
    /// The bounds of the method's own type variables.
    pub variables: Vec<Vec<Ty>>,
    pub throws: Vec<Ty>,
    pub varargs: bool,
    pub access: Access,
    pub is_static: bool,
    pub is_final: bool,
    pub is_abstract: bool,
    /// A constant's value, or an annotation element's default.
    pub value: Option<String>,
    pub doc: Option<String>,
    pub annotations: Vec<Annotation>,
    /// Read from a class file, which has no documentation or parameter names.
    pub compiled: bool,
    /// Added by the compiler, so only compiled callers can use it.
    pub synthetic: bool,
}

impl Member {
    pub fn new(kind: MemberKind, name: String, ty: Ty) -> Self {
        Self {
            kind,
            name,
            parameters: Vec::new(),
            parameter_names: Vec::new(),
            erased_parameters: Vec::new(),
            erased_ty: ty.clone(),
            ty,
            variables: Vec::new(),
            throws: Vec::new(),
            varargs: false,
            access: Access::Public,
            is_static: false,
            is_final: false,
            is_abstract: false,
            value: None,
            doc: None,
            annotations: Vec::new(),
            compiled: false,
            synthetic: false,
        }
    }

    pub fn is_field(&self) -> bool {
        matches!(self.kind, MemberKind::Field | MemberKind::EnumConstant)
    }

    /// Every class has these, so an interface that repeats one asks for nothing new.
    pub fn is_object_method(&self) -> bool {
        self.kind == MemberKind::Method
            && match self.name.as_str() {
                "equals" => self.erased_parameters == [Ty::class("java.lang.Object")],
                "hashCode" | "toString" => self.parameters.is_empty(),
                _ => false,
            }
    }

    /// The name, with parameter types for methods.
    pub fn label(&self) -> String {
        if self.is_field() {
            return self.name.clone();
        }
        let mut parameters: Vec<String> = self.parameters.iter().map(Ty::to_string).collect();
        if self.varargs
            && let Some(last) = parameters.last_mut()
        {
            *last = format!("{}...", last.trim_end_matches("[]"));
        }
        format!("{}({})", self.name, parameters.join(", "))
    }

    /// Whether the same call could fit both methods.
    pub fn overlaps(&self, other: &Self) -> bool {
        let (a, b) = (&self.parameters, &other.parameters);
        let same_count = a.len() == b.len()
            || self.varargs && b.len() + 1 >= a.len()
            || other.varargs && a.len() + 1 >= b.len();
        !self.is_field()
            && self.kind == other.kind
            && self.name == other.name
            && same_count
            && (self.varargs || other.varargs || a.iter().zip(b).all(|(a, b)| overlap(a, b)))
    }

    fn substitute(&self, variables: &Variables) -> Self {
        let all = |types: &[Ty]| types.iter().map(|ty| ty.substitute(variables)).collect();
        Self {
            parameters: all(&self.parameters),
            ty: self.ty.substitute(variables),
            throws: all(&self.throws),
            variables: self.variables.iter().map(|bounds| all(bounds)).collect(),
            ..self.clone()
        }
    }
}

#[derive(Debug)]
pub struct TypeModel {
    pub name: ClassName,
    pub kind: Kind,
    /// Whether callers can name it. If not, it is listed because a visible member uses it.
    pub visible: bool,
    /// Whether code outside the package can extend it, directly or through a subclass.
    pub extendable: bool,
    pub access: Access,
    pub is_abstract: bool,
    pub is_static: bool,
    pub is_final: bool,
    pub is_sealed: bool,
    /// The bounds of each type parameter.
    pub parameters: Vec<Vec<Ty>>,
    pub supers: Vec<Ty>,
    pub permits: Vec<ClassName>,
    pub components: Vec<String>,
    pub members: Vec<Member>,
    pub doc: Option<String>,
    pub annotations: Vec<Annotation>,
    /// For a class that declares a version for its serialized data.
    pub serialized: Option<Serialized>,
}

impl TypeModel {
    pub fn is_interface(&self) -> bool {
        matches!(self.kind, Kind::Interface | Kind::Annotation)
    }

    /// The members that subtypes get, unless they have their own.
    pub fn inheritable(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| {
            m.kind != MemberKind::Constructor
                && !m.synthetic
                // Static interface methods aren't inherited.
                && (m.is_field() || !(m.is_static && self.is_interface()))
        })
    }

    fn variable(&self, index: usize) -> VarId {
        VarId::Type(self.name.clone(), index)
    }
}

#[derive(Debug, Default, Clone)]
pub struct PackageModel {
    pub doc: Option<String>,
    pub annotations: Vec<Annotation>,
}

impl PackageModel {
    fn new(header: Header) -> Self {
        Self {
            annotations: inner_annotations("", &header.annotations),
            doc: header.doc,
        }
    }
}

/// What a module's declaration says to other modules.
#[derive(Debug)]
pub struct ModuleModel {
    pub name: String,
    pub is_open: bool,
    pub doc: Option<String>,
    pub annotations: Vec<Annotation>,
    /// Packages, with the modules that each is for, or none if it is for all of them.
    pub exports: Vec<(String, Vec<String>)>,
    pub opens: Vec<(String, Vec<String>)>,
    /// The modules that come along with this one, and whether they can be missing at run time.
    pub requires: Vec<(String, bool)>,
    pub provides: Vec<String>,
    pub uses: Vec<String>,
}

impl ModuleModel {
    fn new(declaration: ModuleDeclaration) -> Self {
        let mut model = Self {
            name: declaration.name,
            is_open: declaration.is_open,
            annotations: inner_annotations("", &declaration.header.annotations),
            doc: declaration.header.doc,
            exports: Vec::new(),
            opens: Vec::new(),
            requires: Vec::new(),
            provides: Vec::new(),
            uses: Vec::new(),
        };
        for directive in declaration.directives {
            match directive {
                Directive::Requires { module, optional } => {
                    model.requires.push((module, optional));
                }
                Directive::Exports { package, to } => model.exports.push((package, to)),
                Directive::Opens { package, to } => model.opens.push((package, to)),
                Directive::Provides(service) => model.provides.push(service),
                Directive::Uses(service) => model.uses.push(service),
            }
        }
        model
    }
}

/// What a class writes when it is serialized.
#[derive(Debug, Clone)]
pub struct Serialized {
    /// Its `serialVersionUID`.
    pub version: String,
    pub fields: Vec<(String, Ty)>,
}

/// One version of the interface, with the libraries it was compiled against.
pub struct Api<'l> {
    pub types: Vec<Rc<TypeModel>>,
    /// The packages that have Javadoc or annotations.
    pub packages: HashMap<String, PackageModel>,
    pub modules: Vec<ModuleModel>,
    index: HashMap<ClassName, Rc<TypeModel>>,
    pub library: &'l Library,
    /// The types from the library that have been read.
    compiled: RefCell<HashMap<ClassName, Option<Rc<TypeModel>>>>,
    supers: RefCell<HashMap<ClassName, Rc<Vec<Ty>>>>,
    /// The bounds of every type's variables.
    bounds: RefCell<HashMap<VarId, Vec<Ty>>>,
}

/// A member that a type inherits.
pub struct Inherited {
    pub member: Member,
    pub owner: ClassName,
}

impl<'l> Api<'l> {
    pub fn read(root: &Path, library: &'l Library) -> Result<Self> {
        let sources = read_sources(root, SUFFIX, add_missing_parts)?;
        if sources.is_empty() {
            bail!("no {SUFFIX} files in it");
        }
        let project = Project::new(&sources, library, true)?;
        let interface = Interface::new(&project)?;
        let mut api = Self {
            types: Vec::new(),
            packages: HashMap::new(),
            modules: Vec::new(),
            index: HashMap::new(),
            library,
            compiled: RefCell::default(),
            supers: RefCell::default(),
            bounds: RefCell::default(),
        };
        for (name, header) in project.packages()? {
            api.packages.insert(name, PackageModel::new(header));
        }
        for (_, declaration) in project.module_declarations()? {
            api.modules.push(ModuleModel::new(declaration));
        }
        let mut types = Vec::new();
        for id in 0..project.types.len() {
            types.push(
                Reader {
                    project: &project,
                    interface: &interface,
                }
                .read(id)?,
            );
        }
        // Erasure needs the bounds of every type's variables, so it comes last.
        types.iter().for_each(|ty| api.add_bounds(ty));
        for mut ty in types {
            for member in &mut ty.members {
                member.erased_parameters = api.erase(&member.parameters, &member.variables);
                member.erased_ty = api.erase_one(&member.ty, &member.variables);
                if member.is_abstract && ty.kind == Kind::Interface && member.is_object_method() {
                    member.is_abstract = false;
                }
            }
            let ty = Rc::new(ty);
            api.index.insert(ty.name.clone(), ty.clone());
            api.types.push(ty);
        }
        Ok(api)
    }

    fn add_bounds(&self, ty: &TypeModel) {
        let mut all = self.bounds.borrow_mut();
        for (i, bounds) in ty.parameters.iter().enumerate() {
            all.insert(ty.variable(i), bounds.clone());
        }
    }

    /// The types that the JVM sees.
    fn erase(&self, types: &[Ty], method_bounds: &[Vec<Ty>]) -> Vec<Ty> {
        types
            .iter()
            .map(|ty| self.erase_one(ty, method_bounds))
            .collect()
    }

    pub fn erase_one(&self, ty: &Ty, method_bounds: &[Vec<Ty>]) -> Ty {
        match ty {
            Ty::Class(name, _) => Ty::Class(name.clone(), Vec::new()),
            Ty::Array(element) => Ty::Array(Box::new(self.erase_one(element, method_bounds))),
            Ty::Var(var) => self.erase_one(
                &first_bound(&self.bounds(var, method_bounds)),
                method_bounds,
            ),
            _ => ty.clone(),
        }
    }

    fn bounds(&self, var: &Var, method_bounds: &[Vec<Ty>]) -> Vec<Ty> {
        match &var.id {
            VarId::Type(..) => self.bounds.borrow().get(&var.id).cloned(),
            VarId::Method(index) | VarId::Chosen(index) => method_bounds.get(*index).cloned(),
        }
        .unwrap_or_default()
    }

    /// A type that is listed in an `.ilock` file.
    pub fn find(&self, name: &ClassName) -> Option<&Rc<TypeModel>> {
        self.index.get(name)
    }

    /// A type that is listed, or that comes from the library.
    pub fn get(&self, name: &ClassName) -> Result<Option<Rc<TypeModel>>> {
        if let Some(ty) = self.find(name) {
            return Ok(Some(ty.clone()));
        }
        if let Some(ty) = self.compiled.borrow().get(name) {
            return Ok(ty.clone());
        }
        let ty = compiled::read(self.library, name)?.map(Rc::new);
        if let Some(ty) = &ty {
            self.add_bounds(ty);
        }
        self.compiled.borrow_mut().insert(name.clone(), ty.clone());
        Ok(ty)
    }

    /// Every supertype, nearest first, with superclasses before interfaces.
    pub fn supertypes(&self, name: &ClassName) -> Result<Rc<Vec<Ty>>> {
        if let Some(supers) = self.supers.borrow().get(name) {
            return Ok(supers.clone());
        }
        let mut out: Vec<Ty> = Vec::new();
        let mut seen = HashSet::from([name.clone()]);
        for ty in self.direct_supertypes(name)? {
            let Ty::Class(parent, arguments) = &ty else {
                continue;
            };
            if !seen.insert(parent.clone()) {
                continue;
            }
            let raw = self.is_raw(parent, arguments)?;
            let variables = self.arguments(parent, arguments)?;
            let inherited = self.supertypes(parent)?;
            out.push(ty);
            for ty in inherited.iter() {
                if let Ty::Class(name, _) = ty
                    && seen.insert(name.clone())
                {
                    out.push(if raw {
                        self.erase_one(ty, &[])
                    } else {
                        ty.substitute(&variables)
                    });
                }
            }
        }
        let out = Rc::new(out);
        self.supers.borrow_mut().insert(name.clone(), out.clone());
        Ok(out)
    }

    fn direct_supertypes(&self, name: &ClassName) -> Result<Vec<Ty>> {
        let ty = self.get(name)?.with_context(|| {
            format!("cannot find {name}; is a library missing from the classpath?")
        })?;
        Ok(ty.supers.clone())
    }

    /// Whether a generic type is used without arguments.
    fn is_raw(&self, name: &ClassName, arguments: &[Ty]) -> Result<bool> {
        let generic = self.get(name)?.is_some_and(|ty| !ty.parameters.is_empty());
        Ok(generic && arguments.is_empty())
    }

    /// Matches a type's variables with its arguments. Without arguments, they become their bounds.
    fn arguments(&self, name: &ClassName, arguments: &[Ty]) -> Result<Variables> {
        let Some(ty) = self.get(name)? else {
            return Ok(Variables::new());
        };
        let variables = ty.parameters.iter().enumerate();
        Ok(variables
            .map(|(i, bounds)| {
                let argument = arguments.get(i).cloned();
                let argument =
                    argument.unwrap_or_else(|| self.erase_one(&first_bound(bounds), &[]));
                (ty.variable(i), argument)
            })
            .collect())
    }

    /// Finds the inherited member that `like` would override or hide.
    pub fn inherited(&self, name: &ClassName, like: &Member) -> Result<Option<Inherited>> {
        if like.kind == MemberKind::Constructor {
            return Ok(None);
        }
        for parent in self.supertypes(name)?.iter() {
            let Ty::Class(owner, arguments) = parent else {
                continue;
            };
            let Some(ty) = self.get(owner)? else {
                continue;
            };
            let variables = self.arguments(owner, arguments)?;
            let found = ty
                .inheritable()
                .filter(|m| m.is_field() == like.is_field() && m.name == like.name)
                .map(|m| m.substitute(&variables))
                .find(|m| {
                    m.erased_parameters == like.erased_parameters
                        || self.erase(&m.parameters, &m.variables) == like.erased_parameters
                });
            if let Some(member) = found {
                return Ok(Some(Inherited {
                    member,
                    owner: owner.clone(),
                }));
            }
        }
        Ok(None)
    }

    /// The type itself and everything it inherits from.
    fn lineage(&self, name: &ClassName) -> Result<Vec<Rc<TypeModel>>> {
        let mut out: Vec<Rc<TypeModel>> = self.get(name)?.into_iter().collect();
        for parent in self.supertypes(name)?.iter() {
            if let Ty::Class(parent, _) = parent {
                out.extend(self.get(parent)?);
            }
        }
        Ok(out)
    }

    /// Whether compiled code that refers to exactly this member would find it.
    pub fn links(&self, name: &ClassName, like: &Member) -> Result<bool> {
        let same = |m: &Member| {
            m.is_field() == like.is_field()
                && m.name == like.name
                && m.erased_parameters == like.erased_parameters
                && m.erased_ty == like.erased_ty
        };
        if like.kind == MemberKind::Constructor {
            return Ok(self
                .get(name)?
                .is_some_and(|ty| ty.members.iter().any(same)));
        }
        let lineage = self.lineage(name)?;
        Ok(lineage.iter().any(|ty| ty.members.iter().any(same)))
    }

    /// Whether a type inherits another method with this name that a call could mean instead.
    pub fn inherits_overload(&self, name: &ClassName, like: &Member) -> Result<bool> {
        let lineage = self.lineage(name)?;
        Ok(lineage
            .iter()
            .skip(1)
            .any(|ty| ty.inheritable().any(|m| m.overlaps(like))))
    }

    /// The abstract methods that a type declares, by name and number of parameters.
    pub fn abstract_methods(&self, name: &ClassName) -> Result<Vec<(String, usize)>> {
        let Some(ty) = self.get(name)? else {
            return Ok(Vec::new());
        };
        let methods = ty.members.iter().filter(|m| m.is_abstract);
        Ok(methods
            .map(|m| (m.name.clone(), m.parameters.len()))
            .collect())
    }

    /// Whether a type has a method, or inherits it, that isn't abstract.
    pub fn implements(&self, name: &ClassName, method: &(String, usize)) -> Result<bool> {
        Ok(self.lineage(name)?.iter().any(|ty| {
            ty.inheritable().any(|m| {
                !m.is_abstract
                    && !m.is_field()
                    && (&m.name, m.parameters.len()) == (&method.0, method.1)
            })
        }))
    }

    /// Whether a lambda can be used as this type.
    pub fn is_functional(&self, ty: &TypeModel) -> Result<bool> {
        if ty.kind != Kind::Interface || ty.is_sealed {
            return Ok(false);
        }
        let mut methods = HashSet::new();
        for parent in self.lineage(&ty.name)? {
            for method in self.abstract_methods(&parent.name)? {
                if !self.implements(&ty.name, &method)? {
                    methods.insert(method);
                }
            }
        }
        Ok(methods.len() == 1)
    }

    pub fn is_subclass(&self, ty: &Ty, parent: &str) -> Result<bool> {
        let Ty::Class(name, _) = ty else {
            return Ok(false);
        };
        if name.is(parent) {
            return Ok(true);
        }
        if self.get(name)?.is_none() {
            return Ok(false);
        }
        let is_parent = |ty: &Ty| matches!(ty, Ty::Class(name, _) if name.is(parent));
        Ok(self.supertypes(name)?.iter().any(is_parent))
    }

    /// Whether arguments of the old types can be passed to the new parameters.
    pub fn accepts(&self, before: &Member, after: &Member) -> Result<Option<bool>> {
        let chosen = before.variables.iter().enumerate();
        let chosen = chosen.map(|(i, _)| {
            let var = Var {
                id: VarId::Chosen(i),
                name: String::new(),
            };
            (VarId::Method(i), Ty::Var(var))
        });
        let before = before.substitute(&chosen.collect());
        let mut variables = Variables::new();
        for (from, to) in before.parameters.iter().zip(&after.parameters) {
            if !self.infer(from, to, &mut variables)? {
                return Ok(None);
            }
        }
        let mut result = Some(true);
        let checks = before.parameters.iter().zip(&after.parameters);
        let checks = checks.map(|(from, to)| (from.clone(), to.substitute(&variables)));
        let checks: Vec<(Ty, Ty)> = checks.collect();
        for (i, wanted) in after.variables.iter().enumerate() {
            if let Some(argument) = variables.get(&VarId::Method(i)) {
                for wanted in wanted {
                    let wanted = wanted.substitute(&variables);
                    let fits = self.is_assignable(argument, &wanted, &before.variables)?;
                    match fits {
                        Some(true) => {}
                        // A generic caller might not fit, but others can.
                        _ if matches!(argument, Ty::Var(_)) => result = None,
                        Some(false) => return Ok(Some(false)),
                        None => result = None,
                    }
                }
            }
        }
        for (from, to) in checks {
            match self.is_assignable(&from, &to, &before.variables)? {
                Some(true) => {}
                Some(false) => return Ok(Some(false)),
                None => result = None,
            }
        }
        Ok(result)
    }

    /// Works out what a method's variables stand for. Returns false if that isn't clear.
    fn infer(&self, from: &Ty, to: &Ty, variables: &mut Variables) -> Result<bool> {
        match (from, to) {
            (Ty::Primitive(_) | Ty::Any, _) => {}
            (Ty::Extends(from) | Ty::Super(from), Ty::Extends(to) | Ty::Super(to)) => {
                return self.infer(from, to, variables);
            }
            (from, Ty::Extends(to) | Ty::Super(to)) => return self.infer(from, to, variables),
            (Ty::Extends(_) | Ty::Super(_), _) => {}
            (from, Ty::Var(var)) if matches!(var.id, VarId::Method(_)) => {
                let known = variables.entry(var.id.clone()).or_insert(from.clone());
                return Ok(known == from);
            }
            (Ty::Array(from), Ty::Array(to)) => return self.infer(from, to, variables),
            (Ty::Class(name, arguments), Ty::Class(to, wanted)) => {
                if let Some(Ty::Class(_, given)) = self.as_parent(name, arguments, to)? {
                    for (from, to) in given.iter().zip(wanted) {
                        if !self.infer(from, to, variables)? {
                            return Ok(false);
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(true)
    }

    /// A type as one of its supertypes, such as `ArrayList<String>` as a `Collection<String>`.
    fn as_parent(&self, name: &ClassName, arguments: &[Ty], to: &ClassName) -> Result<Option<Ty>> {
        if name == to {
            return Ok(Some(Ty::Class(name.clone(), arguments.to_vec())));
        }
        if self.get(name)?.is_none() {
            return Ok(None); // It no longer exists.
        }
        let supers = self.supertypes(name)?;
        let is_parent = |ty: &&Ty| matches!(ty, Ty::Class(name, _) if name == to);
        let raw = self.is_raw(name, arguments)?;
        Ok(match supers.iter().find(is_parent) {
            Some(_) if raw => Some(Ty::Class(to.clone(), Vec::new())),
            Some(parent) => Some(parent.substitute(&self.arguments(name, arguments)?)),
            None => None,
        })
    }

    /// Whether everything that fits one type argument fits another.
    fn contains(
        &self,
        given: &Ty,
        wanted: &Ty,
        bounds: &[Ty],
        variables: &[Vec<Ty>],
    ) -> Result<Option<bool>> {
        if given == wanted {
            return Ok(Some(true));
        }
        let is_object = |ty: &Ty| *ty == Ty::class("java.lang.Object");
        Ok(match (given, wanted) {
            (_, Ty::Any) => Some(true),
            (_, Ty::Extends(to)) if is_object(to) => Some(true),
            (Ty::Any | Ty::Super(_), Ty::Extends(_)) => {
                // The type's own bound might be enough.
                if bounds.is_empty() { Some(false) } else { None }
            }
            (Ty::Extends(from), Ty::Extends(to)) => self.is_assignable(from, to, variables)?,
            (from, Ty::Extends(to)) => self.is_assignable(from, to, variables)?,
            (Ty::Any | Ty::Extends(_), Ty::Super(_)) => Some(false),
            (Ty::Super(from), Ty::Super(to)) => self.is_assignable(to, from, variables)?,
            (from, Ty::Super(to)) => self.is_assignable(to, from, variables)?,
            _ if given.is_open() || wanted.is_open() => None,
            _ => Some(false),
        })
    }

    /// Whether a value of one type can be used as another. `None` means that it depends.
    /// `variables` has the bounds of the variables that a method declares.
    pub fn is_assignable(&self, from: &Ty, to: &Ty, variables: &[Vec<Ty>]) -> Result<Option<bool>> {
        if from == to {
            return Ok(Some(true));
        }
        Ok(match (from, to) {
            (Ty::Primitive(from), Ty::Primitive(to)) => {
                let wider: &[&str] = match from.as_str() {
                    "byte" => &["short", "int", "long", "float", "double"],
                    "short" | "char" => &["int", "long", "float", "double"],
                    "int" => &["long", "float", "double"],
                    "long" => &["float", "double"],
                    "float" => &["double"],
                    _ => &[],
                };
                Some(wider.contains(&to.as_str()))
            }
            // Boxing works in some places but not in others.
            (Ty::Primitive(from), to) => (!boxes(from, to)).then_some(false),
            (from, Ty::Primitive(to)) => (!is_box(from, to)).then_some(false),
            (_, Ty::Class(name, _)) if name.is("java.lang.Object") => Some(true),
            (Ty::Array(from), Ty::Array(to)) => match (&**from, &**to) {
                (Ty::Primitive(_), _) | (_, Ty::Primitive(_)) => Some(false),
                (from, to) => self.is_assignable(from, to, variables)?,
            },
            (Ty::Class(from, arguments), Ty::Class(to, wanted)) => {
                let Some(Ty::Class(_, given)) = self.as_parent(from, arguments, to)? else {
                    return Ok(Some(false));
                };
                if given.is_empty() && wanted.iter().any(|ty| *ty != Ty::Any) {
                    return Ok(None); // Allowed, but with a warning.
                }
                let parameters = self.get(to)?.map(|ty| ty.parameters.clone());
                let parameters = parameters.unwrap_or_default();
                let mut result = Some(true);
                for (i, (given, wanted)) in given.iter().zip(wanted).enumerate() {
                    let bounds = parameters.get(i).map(Vec::as_slice).unwrap_or_default();
                    match self.contains(given, wanted, bounds, variables)? {
                        Some(true) => {}
                        Some(false) => return Ok(Some(false)),
                        None => result = None,
                    }
                }
                result
            }
            (Ty::Var(var), to) => {
                for bound in self.bounds(var, variables) {
                    if self.is_assignable(&bound, to, variables)? == Some(true) {
                        return Ok(Some(true));
                    }
                }
                if from.is_open() || to.is_open() {
                    None
                } else {
                    Some(false)
                }
            }
            _ => Some(false),
        })
    }
}

impl fmt::Display for ClassName {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}", self.package, self.path.join("."))
    }
}

/// Whether some argument could be passed as either type.
fn overlap(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Primitive(a), Ty::Primitive(b)) => (a == "boolean") == (b == "boolean"),
        (Ty::Primitive(primitive), ty) | (ty, Ty::Primitive(primitive)) => boxes(primitive, ty),
        _ => true, // Such as null.
    }
}

/// Whether `ty` is the class that boxes a primitive type.
fn is_box(ty: &Ty, primitive: &str) -> bool {
    let name = match primitive {
        "boolean" => "Boolean",
        "byte" => "Byte",
        "char" => "Character",
        "double" => "Double",
        "float" => "Float",
        "int" => "Integer",
        "long" => "Long",
        "short" => "Short",
        _ => return false,
    };
    *ty == Ty::class(&format!("java.lang.{name}"))
}

/// Whether a primitive value can become a `ty`.
fn boxes(primitive: &str, ty: &Ty) -> bool {
    let general = ["Object", "Number", "Comparable"].map(|name| format!("java.lang.{name}"));
    let is_general = matches!(ty, Ty::Class(name, _) if general.iter().any(|g| name.is(g)));
    primitive != "void" && (is_box(ty, primitive) || is_general || matches!(ty, Ty::Var(_)))
}

fn first_bound(bounds: &[Ty]) -> Ty {
    bounds
        .first()
        .cloned()
        .unwrap_or_else(|| Ty::class("java.lang.Object"))
}

/// Java's grammar needs constructors to have a body, and `.ilock` files leave it out.
fn add_missing_parts(text: String) -> String {
    text.lines()
        .map(|line| match line.strip_suffix(';') {
            Some(start) if is_constructor(start.trim_start()) => format!("{start} {{}}\n"),
            // Nor do they say what provides a service.
            Some(start) if start.trim_start().starts_with("provides ") => {
                format!("{start} with hidden;\n")
            }
            _ => format!("{line}\n"),
        })
        .collect()
}

/// Whether a line is an access modifier, maybe type parameters, and then a name with parameters.
/// A method has a return type before its name.
fn is_constructor(line: &str) -> bool {
    let Some(mut rest) = line
        .strip_prefix("public ")
        .or(line.strip_prefix("protected "))
    else {
        return false;
    };
    if rest.starts_with('<') {
        let mut depth = 0;
        let end = rest.find(|c| {
            depth += i32::from(c == '<') - i32::from(c == '>');
            depth == 0
        });
        rest = end.map_or("", |end| rest[end + 1..].trim_start());
    }
    let name = rest.split('(').next().unwrap_or_default();
    rest.contains('(')
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

struct Reader<'p, 'a> {
    project: &'p Project<'a>,
    interface: &'p Interface<'a>,
}

impl Reader<'_, '_> {
    fn read(&self, id: TypeId) -> Result<TypeModel> {
        let project = self.project;
        let ty = &project.types[id];
        let scope = project.header_scope(id);
        let modifiers = modifiers(ty.node);
        let in_interface = ty.outer.is_some_and(|outer| {
            matches!(
                project.types[outer].kind,
                Kind::Interface | Kind::Annotation
            )
        });

        let mut supers = Vec::new();
        if let Some(clause) = ty.node.child_by_field_name("superclass") {
            supers.extend(self.types(&scope, clause)?);
        } else {
            supers.push(match ty.kind {
                Kind::Enum => Ty::class("java.lang.Enum"),
                Kind::Record => Ty::class("java.lang.Record"),
                Kind::Annotation => Ty::class("java.lang.annotation.Annotation"),
                Kind::Class | Kind::Interface => Ty::class("java.lang.Object"),
            });
        }
        for clause in ["super_interfaces", "extends_interfaces"] {
            if let Some(clause) = child(ty.node, clause) {
                supers.extend(self.types(&scope, clause)?);
            }
        }
        // Object comes last, because an interface's other parents are nearer.
        supers.sort_by_key(|ty| matches!(ty, Ty::Class(name, _) if name.is("java.lang.Object")));

        let permits = match ty.node.child_by_field_name("permits") {
            Some(clause) => self.types(&scope, clause)?,
            None => Vec::new(),
        };
        let mut model = TypeModel {
            name: ty.name.clone(),
            kind: ty.kind,
            visible: self.interface.visible[id],
            extendable: self.interface.extendable[id],
            access: project.access(ty.outer, ty.node),
            is_abstract: modifiers.contains(&"abstract"),
            is_static: ty.kind != Kind::Class || in_interface || modifiers.contains(&"static"),
            is_final: modifiers.contains(&"final") || ty.kind == Kind::Record,
            is_sealed: modifiers.contains(&"sealed"),
            parameters: self.bounds(&scope, ty.node)?,
            supers,
            permits: permits
                .into_iter()
                .filter_map(|ty| match ty {
                    Ty::Class(name, _) => Some(name),
                    _ => None,
                })
                .collect(),
            components: Vec::new(),
            members: Vec::new(),
            doc: project.doc(id, ty.node),
            annotations: self.annotations(&scope, ty.node)?,
            serialized: None,
        };
        let mut version = None;
        let mut fields = Vec::new();
        for node in members(ty.node) {
            if type_kind(node).is_some() {
                continue;
            }
            let modifiers = crate::project::modifiers(node);
            for member in self.members(id, node)? {
                if member.name == "serialVersionUID" && member.is_static && member.is_field() {
                    version.clone_from(&member.value);
                } else if member.kind == MemberKind::Field
                    && !member.is_static
                    && !modifiers.contains(&"transient")
                {
                    fields.push((member.name.clone(), member.ty.clone()));
                }
                // Private fields are only listed because they are serialized.
                if member.access != Access::Private {
                    model.members.push(member);
                }
            }
        }
        model.serialized = version.map(|version| Serialized { version, fields });
        if ty.kind == Kind::Enum && model.visible {
            // Every enum has these two.
            let ty = Ty::Class(ty.name.clone(), Vec::new());
            let method = |name: &str, ty| Member {
                is_static: true,
                ..Member::new(MemberKind::Method, name.into(), ty)
            };
            model.members.push(Member {
                parameters: vec![Ty::class("java.lang.String")],
                parameter_names: vec!["name".into()],
                ..method("valueOf", ty.clone())
            });
            model
                .members
                .push(method("values", Ty::Array(Box::new(ty))));
        }
        if ty.kind == Kind::Record && model.visible {
            self.add_record_members(id, &mut model)?;
        }
        Ok(model)
    }

    /// A record's header implies a constructor and a method for each component.
    fn add_record_members(&self, id: TypeId, model: &mut TypeModel) -> Result<()> {
        let node = self.project.types[id].node;
        let scope = self.project.body_scope(id);
        let name = model.name.path.last().cloned().unwrap_or_default();
        let mut constructor =
            Member::new(MemberKind::Constructor, name, Ty::Primitive("void".into()));
        self.read_parameters(&scope, node, &mut constructor)?;
        constructor.annotations = self.parameter_annotations(&scope, node)?;
        model.components = constructor.parameter_names.clone();
        let mut implied = Vec::new();
        let components = constructor.parameter_names.iter();
        for (i, (name, ty)) in components.zip(&constructor.parameters).enumerate() {
            let mut accessor = Member::new(MemberKind::Method, name.clone(), ty.clone());
            // Changes in the others are only reported for the constructor.
            let annotations = constructor.annotations.iter();
            let annotations = annotations.filter(|a| a.index == i && a.nullness().is_some());
            accessor.annotations = annotations
                .map(|a| Annotation {
                    part: if a.position == 0 { "" } else { "type" },
                    index: 0,
                    ..a.clone()
                })
                .collect();
            implied.push(accessor);
        }
        constructor.access = model.access;
        implied.insert(0, constructor);
        for member in implied {
            let listed = |m: &Member| {
                m.kind == member.kind && m.name == member.name && m.parameters == member.parameters
            };
            if !model.members.iter().any(listed) {
                model.members.push(member);
            }
        }
        Ok(())
    }

    fn members(&self, id: TypeId, node: Node) -> Result<Vec<Member>> {
        let project = self.project;
        let owner = &project.types[id];
        let scope = project.method_scope(id, node);
        let modifiers = modifiers(node);
        let in_interface = matches!(owner.kind, Kind::Interface | Kind::Annotation);
        let name = field_text_of(project, id, node);
        let base = Member {
            access: project.access(Some(id), node),
            is_static: modifiers.contains(&"static"),
            is_final: modifiers.contains(&"final"),
            doc: project.doc(id, node),
            annotations: self.annotations(&scope, node)?,
            ..Member::new(MemberKind::Method, name, Ty::Primitive("void".into()))
        };
        let ty = || -> Result<Ty> {
            let ty = node
                .child_by_field_name("type")
                .context("a member without a type")?;
            self.ty(&scope, ty)
        };
        Ok(match node.kind() {
            "enum_constant" => vec![Member {
                kind: MemberKind::EnumConstant,
                ty: Ty::Class(owner.name.clone(), Vec::new()),
                access: Access::Public,
                is_static: true,
                is_final: true,
                ..base
            }],
            "field_declaration" | "constant_declaration" => {
                let mut out = Vec::new();
                for declarator in declarators(node) {
                    let value = project.field_value(id, node, declarator)?;
                    out.push(Member {
                        kind: MemberKind::Field,
                        name: field_text_of(project, id, declarator),
                        ty: ty()?,
                        is_static: in_interface || base.is_static,
                        is_final: in_interface || base.is_final,
                        value: value.map(|value| value.literal()),
                        ..base.clone()
                    });
                }
                out
            }
            "annotation_type_element_declaration" => {
                let value = node.child_by_field_name("value");
                let value = value
                    .map(|n| project.annotation_value(&scope, n))
                    .transpose()?;
                vec![Member {
                    ty: ty()?,
                    is_abstract: true,
                    value: value.map(|value| canonical(&value)),
                    ..base
                }]
            }
            "method_declaration" | "constructor_declaration" => {
                let is_method = node.kind() == "method_declaration";
                let mut member = Member {
                    kind: if is_method {
                        MemberKind::Method
                    } else {
                        MemberKind::Constructor
                    },
                    ty: if is_method { ty()? } else { base.ty.clone() },
                    is_abstract: modifiers.contains(&"abstract")
                        || in_interface && !base.is_static && !modifiers.contains(&"default"),
                    variables: self.bounds(&scope, node)?,
                    throws: match child(node, "throws") {
                        Some(clause) => self.types(&scope, clause)?,
                        None => Vec::new(),
                    },
                    ..base
                };
                self.read_parameters(&scope, node, &mut member)?;
                vec![member]
            }
            _ => Vec::new(),
        })
    }

    fn read_parameters(&self, scope: &Scope, node: Node, member: &mut Member) -> Result<()> {
        let source = |node| self.project.source_text(scope, node).to_owned();
        let parameters = node
            .child_by_field_name("parameters")
            .context("no parameters")?;
        for parameter in children(parameters) {
            match parameter.kind() {
                "formal_parameter" => {
                    let ty = parameter.child_by_field_name("type").context("no type")?;
                    let name = parameter.child_by_field_name("name").context("no name")?;
                    member.parameters.push(self.ty(scope, ty)?);
                    member.parameter_names.push(source(name));
                }
                "spread_parameter" => {
                    let ty = children(parameter).into_iter().find(|n| is_type(*n));
                    let ty = self.ty(scope, ty.context("no type")?)?;
                    let name = child(parameter, "variable_declarator").context("no name")?;
                    member.parameters.push(Ty::Array(Box::new(ty)));
                    member.parameter_names.push(source(name));
                    member.varargs = true;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn annotations(&self, scope: &Scope, node: Node) -> Result<Vec<Annotation>> {
        let mut annotations = inner_annotations("", &self.project.annotations(scope, node)?);
        // Annotations can also be inside a type, such as `List<@Nullable String>`.
        let mut parts = vec![(
            "type parameters",
            self.interface.type_parameters(scope, node)?,
        )];
        if let Some(ty) = node.child_by_field_name("type") {
            let mut pieces = self.project.resolve_type(scope, ty)?;
            pieces.extend(self.project.dimensions(scope, node)?);
            parts.push(("type", pieces));
        }
        parts.push(("throws", self.interface.throws(scope, node)?));
        for clause in ["superclass", "super_interfaces", "extends_interfaces"] {
            if let Some(clause) = child(node, clause) {
                let types = self.project.type_list(scope, clause)?;
                parts.push(("parents", types.concat()));
            }
        }
        for (part, pieces) in parts {
            annotations.extend(inner_annotations(part, &pieces));
        }
        for annotation in &mut annotations {
            // `java.util.@Nullable List` is another way to write `@Nullable List`.
            if annotation.part == "type" && annotation.position == 0 {
                annotation.part = "";
            }
        }
        // A record's are on its constructor.
        if type_kind(node).is_none() && node.child_by_field_name("parameters").is_some() {
            annotations.extend(self.parameter_annotations(scope, node)?);
        }
        Ok(annotations)
    }

    fn parameter_annotations(&self, scope: &Scope, node: Node) -> Result<Vec<Annotation>> {
        let mut out = Vec::new();
        let parameters = self.interface.parameter_types(scope, node)?;
        for (index, (ty, name, mut pieces)) in parameters.into_iter().enumerate() {
            pieces.extend(ty);
            for mut annotation in inner_annotations("parameters", &pieces) {
                annotation.index = index;
                annotation.parameter.clone_from(&name);
                out.push(annotation);
            }
        }
        Ok(out)
    }

    /// The bounds of each type parameter.
    fn bounds(&self, scope: &Scope, node: Node) -> Result<Vec<Vec<Ty>>> {
        let Some(parameters) = node.child_by_field_name("type_parameters") else {
            return Ok(Vec::new());
        };
        let parameters = children(parameters)
            .into_iter()
            .filter(|n| n.kind() == "type_parameter");
        parameters
            .map(|parameter| match child(parameter, "type_bound") {
                Some(bound) => self.types(scope, bound),
                None => Ok(Vec::new()),
            })
            .collect()
    }

    fn types(&self, scope: &Scope, clause: Node) -> Result<Vec<Ty>> {
        let list = child(clause, "type_list").unwrap_or(clause);
        children(list)
            .into_iter()
            .filter(|n| is_type(*n))
            .map(|n| self.ty(scope, n))
            .collect()
    }

    fn ty(&self, scope: &Scope, node: Node) -> Result<Ty> {
        let types = || children(node).into_iter().filter(|n| is_type(*n));
        Ok(match node.kind() {
            "generic_type" => {
                let outer = self.ty(scope, types().next().context("a bad generic type")?)?;
                let Ty::Class(name, _) = outer else {
                    bail!("a bad generic type")
                };
                let arguments = child(node, "type_arguments").context("no type arguments")?;
                let arguments: Result<Vec<Ty>> = children(arguments)
                    .into_iter()
                    .filter(|n| is_type(*n))
                    .map(|n| self.ty(scope, n))
                    .collect();
                Ty::Class(name, arguments?)
            }
            "annotated_type" => self.ty(scope, types().next().context("a bad type")?)?,
            "array_type" => {
                let element = node.child_by_field_name("element").context("a bad array")?;
                let dimensions = node
                    .child_by_field_name("dimensions")
                    .context("a bad array")?;
                let count = children(dimensions)
                    .iter()
                    .filter(|n| n.kind() == "[")
                    .count();
                (0..count).fold(self.ty(scope, element)?, |element, _| {
                    Ty::Array(Box::new(element))
                })
            }
            "wildcard" => {
                let bound = types()
                    .next()
                    .map(|n| self.ty(scope, n))
                    .transpose()?
                    .map(Box::new);
                match bound {
                    Some(bound) if child(node, "super").is_some() => Ty::Super(bound),
                    Some(bound) => Ty::Extends(bound),
                    None => Ty::Any,
                }
            }
            "scoped_type_identifier"
                if types().next().is_some_and(|n| n.kind() == "generic_type") =>
            {
                // `Outer<A>.Inner`: the outer arguments are left out.
                let outer = self.ty(scope, types().next().context("a bad type")?)?;
                let Ty::Class(outer, _) = outer else {
                    bail!("a bad type")
                };
                let inner = children(node)
                    .into_iter()
                    .next_back()
                    .context("a bad type")?;
                Ty::Class(
                    outer.member(self.project.source_text(scope, inner)),
                    Vec::new(),
                )
            }
            _ => {
                let pieces = self.project.resolve_type(scope, node)?;
                match pieces.iter().find(|p| !matches!(p, Piece::Annotation(_))) {
                    Some(Piece::Class(name)) => Ty::Class(name.clone(), Vec::new()),
                    Some(Piece::Text(name)) => Ty::Primitive(name.clone()),
                    Some(Piece::Var(name, owner)) => {
                        let owner = owner.map(|id| &self.project.types[id]);
                        let variables = owner.map_or(&scope.method_vars, |ty| &ty.type_params);
                        let index = variables.iter().position(|var| var == name);
                        let index = index.context("an unknown type variable")?;
                        Ty::Var(Var {
                            id: match owner {
                                Some(owner) => VarId::Type(owner.name.clone(), index),
                                None => VarId::Method(index),
                            },
                            name: name.clone(),
                        })
                    }
                    _ => bail!("a bad type"),
                }
            }
        })
    }
}

/// The annotations within a type or a list of them, each with its position.
fn inner_annotations(part: &'static str, pieces: &[Piece]) -> Vec<Annotation> {
    let mut position = 0;
    let mut out = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let is_dot =
            |piece: Option<&Piece>| matches!(piece, Some(Piece::Text(text)) if text == ".");
        match piece {
            Piece::Annotation(pieces) => out.extend(Annotation::new(part, position, pieces)),
            // `Map.@Nullable Entry` is one name, like `Map.Entry`.
            _ if is_dot(Some(piece)) || is_dot(pieces.get(i + 1)) => {}
            Piece::Text(text) if text.trim().is_empty() => {}
            Piece::Class(_) | Piece::Var(..) | Piece::Text(_) => position += 1,
        }
    }
    out
}

/// From the least to the most that is promised about a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Nullness {
    Nullable,
    Unknown,
    NonNull,
}

impl Annotation {
    /// Many libraries have their own version of these, with the same names.
    pub fn nullness(&self) -> Option<Nullness> {
        // These describe valid data, so the value can be null until it is checked.
        if self.name.package.ends_with(".validation.constraints") {
            return None;
        }
        match self.name.path.last()?.as_str() {
            "Nullable" | "CheckForNull" | "NullableDecl" => Some(Nullness::Nullable),
            "NonNull" | "Nonnull" | "NotNull" | "NonNullDecl" => Some(Nullness::NonNull),
            _ => None,
        }
    }

    pub fn is_at(&self, other: &Self) -> bool {
        (self.part, self.index, self.position) == (other.part, other.index, other.position)
    }

    /// Whether they say the same about the same thing. Parameters can have another name.
    pub fn is_same(&self, other: &Self) -> bool {
        self.is_at(other) && self.full == other.full
    }

    fn new(part: &'static str, position: usize, pieces: &[Piece]) -> Option<Self> {
        let name = pieces.iter().find_map(|piece| match piece {
            Piece::Class(name) => Some(name.clone()),
            _ => None,
        })?;
        Some(Self {
            part,
            index: 0,
            parameter: String::new(),
            position,
            name,
            short: canonical(pieces),
            full: write_pieces(pieces, &ClassName::full),
        })
    }
}

/// Text that is the same however the types in it were imported.
fn canonical(pieces: &[Piece]) -> String {
    write_pieces(pieces, &|name| name.path.join("."))
}

fn write_pieces(pieces: &[Piece], class: &dyn Fn(&ClassName) -> String) -> String {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.clone(),
            Piece::Var(name, _) => name.clone(),
            Piece::Class(name) => class(name),
            Piece::Annotation(pieces) => write_pieces(pieces, class),
        })
        .collect()
}
