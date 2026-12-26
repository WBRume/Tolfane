use serde_json::Value;
use std::{env, fmt::Write, fs, path::PathBuf};
fn pascal(s: &str) -> String {
    s.split(['.', '_'])
        .map(|a| {
            format!(
                "{}{}",
                a[..1].to_ascii_uppercase(),
                a[1..].to_ascii_lowercase()
            )
        })
        .collect()
}
fn main() {
    let path = "../../contracts/node/operations.json";
    println!("cargo:rerun-if-changed={path}");
    let spec: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let mut kinds = String::new();
    let mut ops=String::from("#[derive(serde::Deserialize,serde::Serialize)] #[serde(tag=\"op\",content=\"params\",deny_unknown_fields)] pub enum Command {\n");
    for (name, fields) in spec.as_object().unwrap() {
        let variant = pascal(name);
        writeln!(ops, "#[serde(rename={name:?})]{variant}{{").unwrap();
        for (k, kind) in fields.as_object().unwrap() {
            let field = k.trim_end_matches('?');
            let sig = kind.as_str().unwrap();
            let mut enum_name = String::new();
            let mut ty = match sig.trim_end_matches('?') {
                "str" => "String",
                "UUID" => "uuid::Uuid",
                "float" => "f64",
                "int" => "i64",
                "bool" => "bool",
                "RepositorySpec" => "Repository",
                "list[RepositorySpec]" => "Vec<Repository>",
                "list[str]" => "Vec<String>",
                "dict" => "serde_json::Map<String,Value>",
                "dict[str, str]" => "std::collections::BTreeMap<String,String>",
                "dict[str, list[str]]" => "std::collections::BTreeMap<String,Vec<String>>",
                "list[dict[str, str]]" => "Vec<std::collections::BTreeMap<String,String>>",
                other if other.contains('|') => {
                    let tag = variant.clone() + &pascal(field);
                    writeln!(
                        kinds,
                        "#[derive(serde::Deserialize,serde::Serialize)] pub enum {tag}{{"
                    )
                    .unwrap();
                    for item in other.split('|') {
                        writeln!(kinds, "#[serde(rename={item:?})]{},", pascal(item)).unwrap();
                    }
                    kinds.push_str("}\n");
                    enum_name.push_str(&tag);
                    &enum_name
                }
                _ => panic!("invalid field type {sig}"),
            }
            .to_string();
            if k.ends_with('?') || sig.ends_with('?') {
                ty = format!("Option<{ty}>");
                ops.push_str("#[serde(default,skip_serializing_if=\"Option::is_none\")]");
            }
            writeln!(ops, "{field}:{ty},").unwrap();
        }
        ops.push_str("},\n");
    }
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ops.rs"),
        kinds + &ops + "}\n",
    )
    .unwrap();
}
