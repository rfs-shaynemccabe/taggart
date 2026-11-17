//! The languages the extractors read, each through its own server and
//! artifact: what files it opens, as what, and which extractor it is.

/// A language, as `taggart-lsp --language` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    /// TypeScript and JavaScript, AMD modules included, through `tsc --lsp`.
    TypeScript,
    /// Rust, through rust-analyzer.
    Rust,
    /// C#, through csharp-ls on the host's .NET SDK.
    CSharp,
    /// JSON and JSONC documents, through `taggart-json-ls`.
    Json,
    /// Terraform's `.tf` files, parsed in the extractor ([`crate::terraform`]).
    Terraform,
}

impl Language {
    pub const ALL: [Language; 5] = [Language::TypeScript, Language::Rust, Language::CSharp, Language::Json, Language::Terraform];

    /// `ts`, `rust`, `csharp`, `json` or `terraform`.
    pub fn from_flag(flag: &str) -> Option<Language> {
        match flag {
            "ts" | "typescript" | "js" | "javascript" => Some(Language::TypeScript),
            "rust" | "rs" => Some(Language::Rust),
            "csharp" | "cs" => Some(Language::CSharp),
            "json" => Some(Language::Json),
            "terraform" | "tf" => Some(Language::Terraform),
            _ => None,
        }
    }

    pub fn flag(self) -> &'static str {
        match self {
            Language::TypeScript => "ts",
            Language::Rust => "rust",
            Language::CSharp => "csharp",
            Language::Json => "json",
            Language::Terraform => "terraform",
        }
    }

    /// Whether it is read without a language server.
    pub fn serverless(self) -> bool {
        self == Language::Terraform
    }

    /// The extractor that reads it.
    pub fn extractor(self) -> &'static str {
        match self {
            Language::TypeScript => "extractor:lsp",
            Language::Rust => "extractor:lsp-rust",
            Language::CSharp => "extractor:lsp-csharp",
            Language::Json => "extractor:lsp-json",
            Language::Terraform => "extractor:lsp-terraform",
        }
    }

    /// Whether it reads the tree-relative `path`: by extension, never
    /// under `node_modules`, and never a declaration file, a build output
    /// directory, a lockfile, or a module Terraform downloaded.
    pub fn reads(self, path: &str) -> bool {
        let under = |dir: &str| path.split('/').rev().skip(1).any(|p| p == dir);
        if under("node_modules") || under(crate::SCRATCH_DIR) {
            return false;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        match self {
            Language::TypeScript => {
                [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| name.ends_with(e))
                    && ![".d.ts", ".d.mts", ".d.cts"].iter().any(|e| name.ends_with(e))
            }
            Language::Rust => name.ends_with(".rs") && !under("target"),
            Language::CSharp => name.ends_with(".cs") && !under("bin") && !under("obj"),
            Language::Json => {
                (name.ends_with(".json") || name.ends_with(".jsonc"))
                    && !matches!(name, "package-lock.json" | "npm-shrinkwrap.json" | "composer.lock" | "project.assets.json")
            }
            Language::Terraform => name.ends_with(".tf") && !under(".terraform"),
        }
    }

    /// The `languageId` a file is opened as.
    pub fn language_id(self, path: &str) -> &'static str {
        let ext = path.rsplit('.').next().unwrap_or("");
        match (self, ext) {
            (Language::TypeScript, "tsx") => "typescriptreact",
            (Language::TypeScript, "jsx") => "javascriptreact",
            (Language::TypeScript, "js" | "mjs" | "cjs") => "javascript",
            (Language::TypeScript, _) => "typescript",
            (Language::Rust, _) => "rust",
            (Language::CSharp, _) => "csharp",
            (Language::Json, "jsonc") => "jsonc",
            (Language::Json, _) => "json",
            (Language::Terraform, _) => "terraform",
        }
    }

    /// The prefix of the nodes its files are revisions of.
    pub fn file_prefix(self) -> &'static str {
        match self {
            Language::Json => "doc",
            _ => "mod",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_language_reads_its_own_files() {
        let reads = |l: Language| {
            [
                "src/a.ts", "src/view.tsx", "src/a.js", "src/b.cjs", "src/types.d.ts", "node_modules/x/index.ts", "src/lib.rs",
                "target/debug/build.rs", "src/A.cs", "obj/Gen.cs", "package.json", "package-lock.json", "tsconfig.jsonc",
                "README.md", ".taggart/rust-project.json", "infra/main.tf", "infra/.terraform/modules/vpc/main.tf", "infra/dev.tfvars",
            ]
            .into_iter()
            .filter(|p| l.reads(p))
            .collect::<Vec<_>>()
        };
        assert_eq!(reads(Language::TypeScript), ["src/a.ts", "src/view.tsx", "src/a.js", "src/b.cjs"]);
        assert_eq!(reads(Language::Rust), ["src/lib.rs"]);
        assert_eq!(reads(Language::CSharp), ["src/A.cs"]);
        assert_eq!(reads(Language::Json), ["package.json", "tsconfig.jsonc"]);
        assert_eq!(reads(Language::Terraform), ["infra/main.tf"]);
        assert_eq!(Language::TypeScript.language_id("a.cjs"), "javascript");
        assert!(Language::ALL.iter().all(|l| Language::from_flag(l.flag()) == Some(*l)));
    }
}
