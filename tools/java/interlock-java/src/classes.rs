//! Compiled classes: the JDK's own library and whatever is on the classpath.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context, Result, anyhow};
use cafebabe::{
    ClassAccessFlags, ParseOptions,
    attributes::{AnnotationElementValue, AttributeData},
    constant_pool::LiteralConstant,
};
use jimage_rs::JImage;
use zip::ZipArchive;

use crate::consts::Const;

/// The parts of a class file needed to resolve names and constants.
#[derive(Debug)]
pub struct Class {
    pub public: bool,
    /// Superclass and interfaces, as binary names such as `java/util/Map$Entry`.
    pub supers: Vec<String>,
    /// Every field, with its value if it is a compile-time constant.
    pub fields: HashMap<String, Option<Const>>,
    /// The `@Retention` of an annotation type.
    pub retention: Option<String>,
}

enum Location {
    File(PathBuf),
    Jar { jar: usize, entry: usize },
    Image(String),
}

/// All compiled classes that can be named, indexed by binary name.
pub struct Library {
    index: HashMap<String, Location>,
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
            if let Some(class) = name.strip_suffix(".class") {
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
            if let Some(name) = archive.name_for_index(entry)
                && let Some(name) = name?.strip_suffix(".class")
                && !name.starts_with("META-INF/")
            {
                self.add(name.to_owned(), Location::Jar { jar, entry });
            }
        }
        self.jars.push(RefCell::new(archive));
        Ok(())
    }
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
        let value = value.and_then(|value| value.convert(&field.descriptor.to_string()));
        (field.name.to_string(), value)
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
        supers: supers.map(|name| name.to_string()).collect(),
        fields: fields.collect(),
        retention,
    })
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
