mod bruno;
mod insomnia;
mod postman;

use std::{fs, io::Read, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::{openapi::ImportedCollection, variables::Variable};

const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Source {
    Postman,
    Bruno,
    Insomnia,
}

impl Source {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Postman => "Postman",
            Self::Bruno => "Bruno",
            Self::Insomnia => "Insomnia",
        }
    }

    pub(crate) fn read(self, path: &Path) -> Result<Import> {
        (|| match self {
            Self::Postman => postman::parse(&serde_json::from_str(&read_text(path)?)?),
            Self::Bruno => bruno::read(path),
            Self::Insomnia => insomnia::parse(&insomnia_document(&read_text(path)?)?),
        })()
        .with_context(|| format!("Could not import {} from {}", self.label(), path.display()))
    }
}

#[derive(Default)]
pub(crate) struct Import {
    pub(crate) collections: Vec<ImportedCollection>,
    pub(crate) environments: Vec<ImportedEnvironment>,
    pub(crate) warnings: Vec<String>,
}

impl Import {
    pub(crate) fn extend(&mut self, other: Self) {
        self.collections.extend(other.collections);
        self.environments.extend(other.environments);
        for warning in other.warnings {
            warn(&mut self.warnings, warning);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.collections.is_empty() && self.environments.is_empty()
    }
}

pub(crate) struct ImportedEnvironment {
    pub(crate) name: String,
    pub(crate) variables: Vec<Variable>,
}

fn warn(warnings: &mut Vec<String>, warning: impl Into<String>) {
    let warning = warning.into();
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

fn read_text(path: &Path) -> Result<String> {
    ensure!(fs::metadata(path)?.is_file(), "Expected an export file");
    let mut buffer = String::new();
    fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut buffer)?;
    ensure!(
        buffer.len() as u64 <= MAX_FILE_BYTES,
        "Export file exceeds 32 MiB"
    );
    if buffer.starts_with('\u{feff}') {
        buffer.drain(..'\u{feff}'.len_utf8());
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_multiple_insomnia_yaml_documents_from_one_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("insomnia.yaml");
        fs::write(
            &path,
            "\u{feff}type: collection.insomnia.rest/5.0\nname: First\ncollection: []\n---\ntype: collection.insomnia.rest/5.0\nname: Second\ncollection: []\n",
        )?;
        let import = Source::Insomnia.read(&path)?;
        let names: Vec<_> = import
            .collections
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(names, ["First", "Second"]);
        Ok(())
    }
}

fn insomnia_document(text: &str) -> Result<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Ok(value);
    }
    let mut values = serde_yaml::Deserializer::from_str(text)
        .map(Value::deserialize)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if values.len() == 1 {
        values.pop().expect("one document")
    } else {
        Value::Array(values)
    })
}
