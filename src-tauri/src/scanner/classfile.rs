//! Разбор .class-файлов без внешней Java (крейт cafebabe).
//!
//! Сканируется constant pool: строковые константы (URL, пути, команды),
//! ссылки на методы и поля (`Runtime.exec`, `URLClassLoader` и т.п.) и имена
//! классов (mixin-цели, обфускация). Полный байткод не разбирается — для
//! статических правил сканера достаточно пула констант.


use std::collections::HashSet;

/// Максимум строковых констант, извлекаемых из одного класса: защита от
/// архивов-пустышек с миллионом констант.
const MAX_STRINGS: usize = 4096;

/// Максимум int-констант из пула (для правила отложенного запуска).
const MAX_INTS: usize = 512;

/// Ссылка на метод из constant pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MethodCall {
    /// Класс-владелец в бинарной форме: `java/lang/Runtime`.
    pub class: String,
    pub name: String,
    /// Дескриптор метода: `()Ljava/lang/Process;`.
    pub descriptor: String,
}

/// Ссылка на поле из constant pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FieldRef {
    pub class: String,
    pub name: String,
    /// Дескриптор поля: `Ljava/lang/String;`.
    pub descriptor: String,
}

/// Разобранный class-файл: только то, что нужно правилам сканера.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClassData {
    /// Бинарное имя класса: `com/example/mymod/Foo`.
    pub name: String,
    /// Реализуемые интерфейсы (бинарные имена).
    pub interfaces: Vec<String>,
    /// Уникальные строковые константы в порядке появления.
    pub strings: Vec<String>,
    /// Классы, упомянутые в пуле (ClassInfo): цели @Mixin, ссылки на
    /// Unsafe, скриптовые движки и т.п.
    pub class_refs: Vec<String>,
    /// Explicit targets of SpongePowered @Mixin, read from annotation attributes.
    pub mixin_targets: Vec<String>,
    /// Class-level annotations could not be decoded; constant pool was still scanned.
    pub partial_annotations: bool,
    /// Ссылки на методы (включая interface method ref).
    pub method_calls: Vec<MethodCall>,
    /// Ссылки на поля.
    pub field_refs: Vec<FieldRef>,
    /// Имена объявленных методов — для эвристики обфускации (a/b/c).
    pub declared_methods: Vec<String>,
    /// Число методов с флагом native (JNI).
    pub native_methods: usize,
    /// Int-константы пула (например, аргументы Thread.sleep).
    pub int_constants: Vec<i32>,
}

/// Locate the class attribute table without interpreting its contents. This
/// fallback is used only for the library's class annotation descriptor error;
/// all constant-pool and member structures still go through cafebabe afterwards.
fn without_class_attributes(bytes: &[u8]) -> Option<Vec<u8>> {
    fn take<'a>(bytes: &'a [u8], pos: &mut usize, count: usize) -> Option<&'a [u8]> {
        let end = pos.checked_add(count)?;
        let slice = bytes.get(*pos..end)?;
        *pos = end;
        Some(slice)
    }
    fn u2(bytes: &[u8], pos: &mut usize) -> Option<usize> {
        Some(u16::from_be_bytes(take(bytes, pos, 2)?.try_into().ok()?) as usize)
    }
    if bytes.get(..4)? != [0xCA, 0xFE, 0xBA, 0xBE] { return None; }
    let mut pos = 8;
    let count = u2(bytes, &mut pos)?;
    let mut index = 1;
    while index < count {
        let tag = *take(bytes, &mut pos, 1)?.first()?;
        let size = match tag {
            1 => u2(bytes, &mut pos)?,
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => 4,
            5 | 6 => { index += 1; 8 },
            7 | 8 | 16 | 19 | 20 => 2,
            15 => 3,
            _ => return None,
        };
        take(bytes, &mut pos, size)?;
        index += 1;
    }
    take(bytes, &mut pos, 6)?; // class flags, this and super
    let interfaces = u2(bytes, &mut pos)?;
    take(bytes, &mut pos, interfaces.checked_mul(2)?)?;
    // Fields then methods, preserving all member attributes.
    for _ in 0..2 {
        let members = u2(bytes, &mut pos)?;
        for _ in 0..members {
            take(bytes, &mut pos, 6)?;
            let attributes = u2(bytes, &mut pos)?;
            for _ in 0..attributes {
                take(bytes, &mut pos, 2)?;
                let size = u32::from_be_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?) as usize;
                take(bytes, &mut pos, size)?;
            }
        }
    }
    let prefix = pos;
    let attributes = u2(bytes, &mut pos)?;
    for _ in 0..attributes {
        take(bytes, &mut pos, 2)?;
        let size = u32::from_be_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?) as usize;
        take(bytes, &mut pos, size)?;
    }
    if pos != bytes.len() { return None; }
    let mut copy = bytes[..prefix].to_vec();
    copy.extend_from_slice(&[0, 0]); // class attributes only
    Some(copy)
}

/// Разбирает один .class. `None`, если файл битый или это не class-файл.
pub(crate) fn parse(bytes: &[u8]) -> Option<ClassData> {
    let mut options = cafebabe::ParseOptions::default();
    options.parse_bytecode(false);
    let fallback;
    let (cf, partial_annotations) = match cafebabe::parse_class_with_options(bytes, &options) {
        Ok(cf) => (cf, false),
        Err(e) if e.to_string().starts_with("Invalid classinfo descriptor") && e.to_string().ends_with("of class") => {
            fallback = without_class_attributes(bytes)?;
            (cafebabe::parse_class_with_options(&fallback, &options).ok()?, true)
        }
        Err(_) => return None,
    };
    let mut data = ClassData {
        partial_annotations,
        name: cf.this_class.to_string(),
        interfaces: cf.interfaces.iter().map(|s| s.to_string()).collect(),
        ..ClassData::default()
    };

    let mut seen_strings = HashSet::new();
    let mut seen_classes = HashSet::new();

    for item in cf.constantpool_iter() {
        use cafebabe::constant_pool::{ConstantPoolItem, LiteralConstant};
        match item {
            ConstantPoolItem::ClassInfo(name) => {
                if seen_classes.insert(name.to_string()) { data.class_refs.push(name.to_string()); }
            }
            ConstantPoolItem::LiteralConstant(LiteralConstant::String(s)) => {
                if data.strings.len() < MAX_STRINGS {
                    if seen_strings.insert(s.to_string()) { data.strings.push(s.to_string()); }
                }
            }
            ConstantPoolItem::LiteralConstant(LiteralConstant::Integer(v)) => {
                if data.int_constants.len() < MAX_INTS {
                    data.int_constants.push(v);
                }
            }
            ConstantPoolItem::MethodRef(r) | ConstantPoolItem::InterfaceMethodRef(r) => {
                data.method_calls.push(MethodCall {
                    class: r.class_name.to_string(),
                    name: r.name_and_type.name.to_string(),
                    descriptor: r.name_and_type.descriptor.to_string(),
                });
            }
            ConstantPoolItem::FieldRef(r) => {
                data.field_refs.push(FieldRef {
                    class: r.class_name.to_string(),
                    name: r.name_and_type.name.to_string(),
                    descriptor: r.name_and_type.descriptor.to_string(),
                });
            }
            _ => {}
        }
    }

    use cafebabe::attributes::{AnnotationElementValue as Value, AttributeData};
    fn targets(value: &Value<'_>, out: &mut Vec<String>) {
        match value {
            Value::ClassLiteral { class_name } | Value::StringConstant(class_name) => {
                out.push(class_name.replace('.', "/"));
            }
            Value::ArrayValue(values) => for v in values { targets(v, out); },
            _ => {}
        }
    }
    for attr in &cf.attributes {
        let annotations = match &attr.data {
            AttributeData::RuntimeVisibleAnnotations(a) | AttributeData::RuntimeInvisibleAnnotations(a) => a,
            _ => continue,
        };
        for annotation in annotations {
            if annotation.type_descriptor.to_string() == "Lorg/spongepowered/asm/mixin/Mixin;" {
                for element in &annotation.elements {
                    if matches!(element.name.as_ref(), "value" | "targets") {
                        targets(&element.value, &mut data.mixin_targets);
                    }
                }
            }
        }
    }

    for m in &cf.methods {
        if m.access_flags.contains(cafebabe::MethodAccessFlags::NATIVE) {
            data.native_methods += 1;
        }
        data.declared_methods.push(m.name.to_string());
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use crate::scanner::synthetic::{jar, ClassBuilder};
    use super::*;

    #[test]
    fn invalid_class_annotation_retains_constant_pool_evidence() {
        let mut bytes = ClassBuilder::new("fixture/Main").mixin("fixture/Target")
            .string("fixture sentinel").build();
        let descriptor = b"Lfixture/Target;";
        let at = bytes.windows(descriptor.len()).position(|w| w == descriptor).unwrap();
        bytes[at] = b'X'; // malformed class annotation only; no executable code
        let parsed = parse(&bytes).expect("recover constant pool");
        assert!(parsed.partial_annotations);
        assert_eq!(parsed.strings, vec!["fixture sentinel"]);
        assert!(parsed.mixin_targets.is_empty());
        bytes.pop();
        assert!(parse(&bytes).is_none());
    }

    #[test]
    fn parses_strings_and_method_refs() {
        let bytes = ClassBuilder::new("com/example/mymod/Foo")
            .string("https://discord.com/api/webhooks/123/abc")
            .method_ref("java/lang/Runtime", "exec", "(Ljava/lang/String;)Ljava/lang/Process;")
            .build();
        let d = match parse(&bytes) {
            Some(d) => d,
            None => panic!("синтетический class должен разбираться"),
        };
        assert_eq!(d.name, "com/example/mymod/Foo");
        assert!(d
            .strings
            .iter()
            .any(|s| s.contains("discord.com/api/webhooks")));
        assert_eq!(d.method_calls.len(), 1);
        assert_eq!(d.method_calls[0].class, "java/lang/Runtime");
        assert_eq!(d.method_calls[0].name, "exec");
    }

    #[test]
    fn field_refs_and_interfaces() {
        let bytes = ClassBuilder::new("com/example/Bar")
            .field_ref("java/lang/System", "out", "Ljava/io/PrintStream;")
            .interface("org/spongepowered/asm/mixin/Mixin")
            .build();
        let d = parse(&bytes).expect("class");
        assert_eq!(d.field_refs.len(), 1);
        assert_eq!(d.field_refs[0].name, "out");
        assert_eq!(d.interfaces, vec!["org/spongepowered/asm/mixin/Mixin"]);
    }

    #[test]
    fn declared_methods_are_collected() {
        let bytes = ClassBuilder::new("com/example/Baz")
            .method("a", "()V")
            .method("onInitialize", "()V")
            .build();
        let d = parse(&bytes).expect("class");
        assert_eq!(d.declared_methods, vec!["a", "onInitialize"]);
    }

    #[test]
    fn duplicate_strings_deduplicated() {
        let bytes = ClassBuilder::new("com/example/Dup")
            .string("same")
            .string("same")
            .string("other")
            .build();
        let d = parse(&bytes).expect("class");
        assert_eq!(d.strings, vec!["same", "other"]);
    }

    #[test]
    fn interface_method_refs_count_as_calls() {
        let bytes = ClassBuilder::new("com/example/Iface")
            .interface_method_ref(
                "javax/script/Invocable",
                "invokeFunction",
                "(Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/Object;",
            )
            .build();
        let d = parse(&bytes).expect("class");
        assert_eq!(d.method_calls.len(), 1);
        assert_eq!(d.method_calls[0].class, "javax/script/Invocable");
        assert_eq!(d.method_calls[0].name, "invokeFunction");
    }

    #[test]
    fn native_methods_and_int_constants() {
        let bytes = ClassBuilder::new("com/example/Nat")
            .native_method("doThings", "()V")
            .int_constant(3_600_000)
            .build();
        let d = parse(&bytes).expect("class");
        assert_eq!(d.native_methods, 1);
        assert_eq!(d.int_constants, vec![3_600_000]);
    }

    #[test]
    fn class_refs_are_collected() {
        // @Mixin(Target.class) хранит цель как ClassInfo, а не строку.
        let bytes = ClassBuilder::new("com/example/MixinSession")
            .interface("org/spongepowered/asm/mixin/Mixin")
            .method_ref(
                "net/minecraft/util/Session",
                "getToken",
                "()Ljava/lang/String;",
            )
            .build();
        let d = parse(&bytes).expect("class");
        assert!(d.class_refs.iter().any(|c| c == "net/minecraft/util/Session"));
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(parse(b"not a class file at all").is_none());
        assert!(parse(b"").is_none());
        assert!(parse(&[0xCA, 0xFE, 0xBA, 0xBE, 9, 9, 9, 9]).is_none());
    }

    #[test]
    fn jar_round_trip_keeps_entries() {
        let cls = ClassBuilder::new("com/example/Foo").string("hello").build();
        let meta = br#"{"id":"foo","version":"1.0.0","name":"Foo"}"#;
        let bytes = jar(&[
            ("fabric.mod.json".to_string(), meta.to_vec()),
            ("com/example/Foo.class".to_string(), cls),
        ]);
        let cursor = std::io::Cursor::new(&bytes);
        let mut z = match zip::ZipArchive::new(cursor) {
            Ok(z) => z,
            Err(e) => panic!("jar: {e}"),
        };
        assert!(z.by_name("fabric.mod.json").is_ok());
        assert!(z.by_name("com/example/Foo.class").is_ok());
        assert_eq!(z.len(), 2);
    }
}
