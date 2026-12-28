//! Compiled classes: the JDK's own library and whatever is on the classpath.

use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context, Result, anyhow};
use cafebabe::{
    AccessFlags, ClassAccessFlags, FieldAccessFlags, MethodAccessFlags, ParseOptions,
    attributes::{AnnotationElementValue, AttributeData, AttributeInfo, ModuleRequiresFlags},
    constant_pool::LiteralConstant,
};
use jimage_rs::JImage;
use zip::ZipArchive;

use crate::{consts::Const, project::Access};

/// The parts of a class file needed to resolve names and constants.
#[derive(Debug)]
pub struct Class {
    pub public: bool,
    pub is_interface: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    /// Superclass and interfaces, as binary names such as `java/util/Map$Entry`.
    pub supers: Vec<String>,
    /// What the source says about generic types, if it uses any.
    pub signature: Option<String>,
    pub fields: HashMap<String, Field>,
    /// The methods and constructors that other packages can use.
    pub methods: Vec<Method>,
    /// The `@Retention` of an annotation type.
    pub retention: Option<String>,
}

#[derive(Debug)]
pub struct Field {
    /// The value, if it is a compile-time constant.
    pub value: Option<Const>,
    /// The type, in the same form as a method's descriptor.
    pub descriptor: String,
    pub signature: Option<String>,
    pub is_static: bool,
    pub is_final: bool,
    pub access: Access,
}

#[derive(Debug)]
pub struct Method {
    pub name: String,
    pub parameters: Vec<String>,
    /// `V` for `void`.
    pub returns: String,
    pub throws: Vec<String>,
    pub signature: Option<String>,
    pub varargs: bool,
    pub is_static: bool,
    pub is_final: bool,
    pub is_abstract: bool,
    pub access: Access,
    /// Added by the compiler, so callers can't see it in source, but can be linked to it.
    pub synthetic: bool,
}

/// What `import module` needs to know.
#[derive(Debug, Default, Clone)]
pub struct Module {
    pub name: String,
    /// The packages that every other module can use.
    pub exports: Vec<String>,
    /// Modules that come along with this one.
    pub transitive: Vec<String>,
}

enum Location {
    File(PathBuf),
    Jar { jar: usize, entry: usize },
    Image(String),
}

/// All compiled classes that can be named, indexed by binary name.
pub struct Library {
    index: HashMap<String, Location>,
    module_files: Vec<Location>,
    modules: OnceCell<HashMap<String, Module>>,
    jars: Vec<RefCell<ZipArchive<File>>>,
    image: JImage,
    cache: RefCell<HashMap<String, Rc<Class>>>,
}

impl Library {
    pub fn open(java_home: &Path, classpath: &[PathBuf]) -> Result<Self> {
        let path = java_home.join("lib/modules");
        let image = JImage::open(&path)
            .with_context(|| format!("cannot read the JDK's classes from {}", path.display()))?;
        let mut library = Self {
            index: HashMap::new(),
            module_files: Vec::new(),
            modules: OnceCell::new(),
            jars: Vec::new(),
            image,
            cache: RefCell::default(),
        };
        let names: Vec<_> = library
            .image
            .resource_names()?
            .iter()
            .map(|name| name.get_full_name())
            .collect();
        for (module, name) in names {
            if name == "module-info.class" {
                let location = Location::Image(format!("/{module}/{name}"));
                library.module_files.push(location);
            } else if let Some(class) = name.strip_suffix(".class") {
                library.add(
                    class.to_owned(),
                    Location::Image(format!("/{module}/{name}")),
                );
            }
        }
        for entry in classpath {
            library
                .add_classpath_entry(entry)
                .with_context(|| format!("cannot read classpath entry {}", entry.display()))?;
        }
        Ok(library)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Result<Option<Rc<Class>>> {
        if let Some(class) = self.cache.borrow().get(name) {
            return Ok(Some(class.clone()));
        }
        let Some(location) = self.index.get(name) else {
            return Ok(None);
        };
        let class = self
            .read(location)
            .and_then(|bytes| parse_class(&bytes))
            .with_context(|| format!("cannot read class {name}"))?;
        let class = Rc::new(class);
        self.cache
            .borrow_mut()
            .insert(name.to_owned(), class.clone());
        Ok(Some(class))
    }

    pub fn module(&self, name: &str) -> Result<Option<&Module>> {
        if self.modules.get().is_none() {
            let mut modules = HashMap::new();
            for location in &self.module_files {
                let module = self.read(location).and_then(|bytes| parse_module(&bytes));
                let module = module.context("cannot read a module-info.class")?;
                modules.entry(module.name.clone()).or_insert(module);
            }
            let _ = self.modules.set(modules);
        }
        Ok(self.modules.get().and_then(|modules| modules.get(name)))
    }

    fn read(&self, location: &Location) -> Result<Vec<u8>> {
        match location {
            Location::File(path) => Ok(std::fs::read(path)?),
            Location::Jar { jar, entry } => {
                let mut bytes = Vec::new();
                self.jars[*jar]
                    .borrow_mut()
                    .by_index(*entry)?
                    .read_to_end(&mut bytes)?;
                Ok(bytes)
            }
            Location::Image(name) => Ok(self
                .image
                .find_resource(name)?
                .context("missing from the JDK")?
                .into_owned()),
        }
    }

    /// The first class with a given name wins, as it does for `javac`.
    fn add(&mut self, name: String, location: Location) {
        self.index.entry(name).or_insert(location);
    }

    fn add_classpath_entry(&mut self, path: &Path) -> Result<()> {
        if path.file_name().is_some_and(|name| name == "*") {
            let mut jars = Vec::new();
            for entry in std::fs::read_dir(path.parent().unwrap_or(Path::new(".")))? {
                let path = entry?.path();
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
                {
                    jars.push(path);
                }
            }
            jars.sort();
            return jars.iter().try_for_each(|jar| self.add_jar(jar));
        }
        if path.is_dir() {
            self.add_directory(path, "")
        } else {
            self.add_jar(path)
        }
    }

    fn add_directory(&mut self, directory: &Path, prefix: &str) -> Result<()> {
        for entry in std::fs::read_dir(directory)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path.is_dir() {
                self.add_directory(&path, &format!("{prefix}{name}/"))?;
            } else if name == "module-info.class" {
                self.module_files.push(Location::File(path));
            } else if let Some(name) = name.strip_suffix(".class") {
                self.add(format!("{prefix}{name}"), Location::File(path.clone()));
            }
        }
        Ok(())
    }

    fn add_jar(&mut self, path: &Path) -> Result<()> {
        let archive = ZipArchive::new(File::open(path)?)?;
        let jar = self.jars.len();
        for entry in 0..archive.len() {
            let Some(name) = archive.name_for_index(entry).transpose()? else {
                continue;
            };
            // Jars for several Java versions can have it in a folder under `META-INF/versions`.
            if name.rsplit('/').next() == Some("module-info.class") {
                self.module_files.push(Location::Jar { jar, entry });
            } else if let Some(name) = name.strip_suffix(".class")
                && !name.starts_with("META-INF/")
            {
                self.add(name.to_owned(), Location::Jar { jar, entry });
            }
        }
        self.jars.push(RefCell::new(archive));
        Ok(())
    }
}

fn parse_module(bytes: &[u8]) -> Result<Module> {
    let class = cafebabe::parse_class(bytes).map_err(|e| anyhow!("{e}"))?;
    let module = class.attributes.iter().find_map(|a| match &a.data {
        AttributeData::Module(module) => Some(module),
        _ => None,
    });
    let module = module.context("it doesn't describe a module")?;
    let exports = module.exports.iter().filter(|e| e.exports_to.is_empty());
    let requires = module.requires.iter();
    let transitive = requires.filter(|r| r.flags.contains(ModuleRequiresFlags::TRANSITIVE));
    Ok(Module {
        name: module.name.to_string(),
        exports: exports.map(|e| e.package_name.replace('/', ".")).collect(),
        transitive: transitive.map(|r| r.name.to_string()).collect(),
    })
}

fn parse_class(bytes: &[u8]) -> Result<Class> {
    let mut options = ParseOptions::default();
    options.parse_bytecode(false);
    let class = cafebabe::parse_class_with_options(bytes, &options).map_err(|e| anyhow!("{e}"))?;
    let supers = class.super_class.iter().chain(&class.interfaces);
    let fields = class.fields.iter().map(|field| {
        let value = field
            .attributes
            .iter()
            .find_map(|attribute| match &attribute.data {
                AttributeData::ConstantValue(value) => literal(value),
                _ => None,
            });
        let descriptor = field.descriptor.to_string();
        let flags = field.access_flags;
        let field_info = Field {
            value: value.and_then(|value| value.convert(&descriptor)),
            descriptor,
            signature: signature(&field.attributes),
            is_static: flags.contains(FieldAccessFlags::STATIC),
            is_final: flags.contains(FieldAccessFlags::FINAL),
            access: access(flags.bits()),
        };
        (field.name.to_string(), field_info)
    });
    let methods = class.methods.iter().map(|method| {
        let flags = method.access_flags;
        let throws = method.attributes.iter().find_map(|a| match &a.data {
            AttributeData::Exceptions(names) => Some(names),
            _ => None,
        });
        Method {
            name: method.name.to_string(),
            parameters: method
                .descriptor
                .parameters
                .iter()
                .map(|p| p.to_string())
                .collect(),
            returns: method.descriptor.return_type.to_string(),
            throws: throws
                .into_iter()
                .flatten()
                .map(|name| name.to_string())
                .collect(),
            signature: signature(&method.attributes),
            varargs: flags.contains(MethodAccessFlags::VARARGS),
            is_static: flags.contains(MethodAccessFlags::STATIC),
            is_final: flags.contains(MethodAccessFlags::FINAL),
            is_abstract: flags.contains(MethodAccessFlags::ABSTRACT),
            access: access(flags.bits()),
            synthetic: flags.contains(MethodAccessFlags::SYNTHETIC),
        }
    });
    let retention = class.attributes.iter().find_map(|attribute| {
        let AttributeData::RuntimeVisibleAnnotations(annotations) = &attribute.data else {
            return None;
        };
        annotations
            .iter()
            .flat_map(|a| &a.elements)
            .find_map(|element| match &element.value {
                AnnotationElementValue::EnumConstant {
                    type_name,
                    const_name,
                } if type_name.to_string() == "Ljava/lang/annotation/RetentionPolicy;" => {
                    Some(const_name.to_string())
                }
                _ => None,
            })
    });
    Ok(Class {
        public: class.access_flags.contains(ClassAccessFlags::PUBLIC),
        is_interface: class.access_flags.contains(ClassAccessFlags::INTERFACE),
        is_abstract: class.access_flags.contains(ClassAccessFlags::ABSTRACT),
        is_final: class.access_flags.contains(ClassAccessFlags::FINAL),
        signature: signature(&class.attributes),
        supers: supers.map(|name| name.to_string()).collect(),
        fields: fields.collect(),
        methods: methods.filter(|m| m.access >= Access::Protected).collect(),
        retention,
    })
}

fn signature(attributes: &[AttributeInfo]) -> Option<String> {
    attributes.iter().find_map(|a| match &a.data {
        AttributeData::Signature(signature) => Some(signature.to_string()),
        _ => None,
    })
}

fn access(flags: u16) -> Access {
    if flags & AccessFlags::PUBLIC.bits() != 0 {
        Access::Public
    } else if flags & AccessFlags::PROTECTED.bits() != 0 {
        Access::Protected
    } else if flags & AccessFlags::PRIVATE.bits() != 0 {
        Access::Private
    } else {
        Access::Package
    }
}

fn literal(value: &LiteralConstant) -> Option<Const> {
    let text = |text: &str| Const::Str(text.encode_utf16().collect());
    Some(match value {
        LiteralConstant::Integer(v) => Const::Int(*v),
        LiteralConstant::Float(v) => Const::Float(*v),
        LiteralConstant::Long(v) => Const::Long(*v),
        LiteralConstant::Double(v) => Const::Double(*v),
        LiteralConstant::String(v) => text(v),
        LiteralConstant::StringBytes(v) => text(&cesu8::from_java_cesu8(v).ok()?),
    })
}
