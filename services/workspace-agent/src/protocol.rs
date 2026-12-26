use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
#[derive(Serialize, Deserialize)]
pub enum RefType {
    #[serde(rename = "BRANCH")]
    Branch,
    #[serde(rename = "TAG")]
    Tag,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    pub url: String,
    #[serde(default = "root")]
    pub relative: String,
    #[serde(default)]
    pub r#ref: String,
    #[serde(default = "branch")]
    pub ref_type: RefType,
}
fn root() -> String {
    ".".into()
}
fn branch() -> RefType {
    RefType::Branch
}
include!(concat!(env!("OUT_DIR"), "/ops.rs"));
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: Uuid,
    pub node: String,
    pub command: Command,
}
