//! C#, through csharp-ls on the host's .NET SDK.
//!
//! The SDK only evaluates projects and runs Roslyn: nothing is built, run,
//! or restored from the network, and nothing is claimed about what the tree
//! targets (.NET, .NET Framework, Mono and Unity all go the same way). How
//! the tree becomes compilations ([`Layout`]):
//!
//! - every `.csproj` outside `bin/` and `obj/` is SDK-style, when its
//!   `<Project>` names an `Sdk`, and is loaded as it is; or legacy, and is
//!   not loaded, since evaluating it needs .NET Framework or Visual Studio
//!   build targets the host SDK lacks;
//! - a `.sln` is ignored: projects are found by walking the tree;
//! - a `.cs` file belongs to the SDK-style project whose directory is the
//!   deepest above it, which approximates the default compile glob (a
//!   project setting `EnableDefaultCompileItems` false is misread);
//! - every other file is compiled in one catch-all project the extractor
//!   writes to `.taggart/catch-all.csproj` ([`catch_all`]), which lists
//!   them, references every SDK-style project, targets the host's newest
//!   framework, and defines no preprocessor symbols. It alone is restored,
//!   from an empty package source, so offline.
//!
//! Each claim records its compilation, as `@project:<path of its .csproj>`
//! or `@project:catch-all`.
//!
//! Classes, structs and records are classes, interfaces interfaces, taken
//! inside namespaces (file-scoped too) but not inside other types. A
//! declaration is exported when it is `public`, or used from another file.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::code::{listed, text, words, Decl, Kind, Setup, Symbol, CLASS, INTERFACE, NAMESPACE, STRUCT};
use crate::{parent, Lines, SCRATCH_DIR};

/// `@project:` for files no SDK-style project owns.
pub const CATCH_ALL: &str = "catch-all";

/// LSP `SymbolKind`s a server may list a namespace as.
const MODULE: u64 = 2;
const PACKAGE: u64 = 4;

/// How the tree's C# files are compiled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// SDK-style projects, loaded as they are.
    pub sdk: Vec<String>,
    /// Legacy projects, not loaded.
    pub legacy: Vec<String>,
    /// Each file's project, or [`CATCH_ALL`].
    pub owner: BTreeMap<String, String>,
}

impl Layout {
    /// The files the catch-all compiles.
    pub fn stray(&self) -> Vec<&str> {
        self.owner.iter().filter(|(_, p)| *p == CATCH_ALL).map(|(f, _)| f.as_str()).collect()
    }
}

/// Whether a project file is SDK-style: its `<Project>` element names an
/// `Sdk`, or it imports one with `<Sdk Name="..."/>`.
pub fn is_sdk_style(text: &str) -> bool {
    let Some(start) = text.find("<Project") else { return false };
    let tag = &text[start..text[start..].find('>').map_or(text.len(), |e| start + e)];
    tag.split_whitespace().any(|a| a.starts_with("Sdk=")) || text.contains("<Sdk ")
}

/// Lays out `files` over `projects`, each a project file of the tree with
/// its text.
pub fn layout(projects: &[(String, String)], files: &[String]) -> Layout {
    let mut l = Layout::default();
    for (path, text) in projects {
        if is_sdk_style(text) {
            l.sdk.push(path.clone());
        } else {
            l.legacy.push(path.clone());
        }
    }
    for f in files {
        let under = |p: &&String| {
            let dir = parent(p);
            dir.is_empty() || f.starts_with(&format!("{dir}/"))
        };
        let owner = l.sdk.iter().filter(under).max_by_key(|p| (parent(p).len(), std::cmp::Reverse(p.as_str())));
        l.owner.insert(f.clone(), owner.cloned().unwrap_or_else(|| CATCH_ALL.to_string()));
    }
    l
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The catch-all project, in `.taggart/`: it compiles `stray` and
/// references `sdk`, for `net<major>.0`.
pub fn catch_all(major: u32, stray: &[&str], sdk: &[String]) -> String {
    let mut out = format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\">
  <PropertyGroup>
    <TargetFramework>net{major}.0</TargetFramework>
    <LangVersion>latest</LangVersion>
    <OutputType>Library</OutputType>
    <EnableDefaultCompileItems>false</EnableDefaultCompileItems>
    <ImplicitUsings>disable</ImplicitUsings>
    <Nullable>disable</Nullable>
    <AllowUnsafeBlocks>true</AllowUnsafeBlocks>
    <DefineConstants></DefineConstants>
  </PropertyGroup>
"
    );
    for (items, element) in [(stray.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "Compile"), (sdk.to_vec(), "ProjectReference")] {
        if items.is_empty() {
            continue;
        }
        out.push_str("  <ItemGroup>\n");
        for i in items {
            out.push_str(&format!("    <{element} Include=\"../{}\" />\n", xml(&i)));
        }
        out.push_str("  </ItemGroup>\n");
    }
    out.push_str("</Project>\n");
    out
}

/// A GUID for a path, the same each time.
fn guid(path: &str) -> String {
    let h: String = Sha256::digest(path.as_bytes()).iter().take(16).map(|b| format!("{b:02X}")).collect();
    format!("{{{}-{}-{}-{}-{}}}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A solution in `.taggart/` listing `projects` (paths of the tree, or
/// ones inside `.taggart/`, given as `.taggart/<name>`).
pub fn solution(projects: &[String]) -> String {
    const CSHARP: &str = "{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}";
    let rel = |p: &str| match p.strip_prefix(".taggart/") {
        Some(inside) => inside.replace('/', "\\"),
        None => format!("..\\{}", p.replace('/', "\\")),
    };
    let mut out = String::from("\u{feff}\nMicrosoft Visual Studio Solution File, Format Version 12.00\n# Visual Studio Version 17\n");
    for p in projects {
        let name = p.rsplit('/').next().unwrap_or(p).trim_end_matches(".csproj");
        out.push_str(&format!("Project(\"{CSHARP}\") = \"{name}\", \"{}\", \"{}\"\nEndProject\n", rel(p), guid(p)));
    }
    out.push_str("Global\n\tGlobalSection(SolutionConfigurationPlatforms) = preSolution\n\t\tDebug|Any CPU = Debug|Any CPU\n\tEndGlobalSection\n");
    out.push_str("\tGlobalSection(ProjectConfigurationPlatforms) = postSolution\n");
    for p in projects {
        let g = guid(p);
        out.push_str(&format!("\t\t{g}.Debug|Any CPU.ActiveCfg = Debug|Any CPU\n\t\t{g}.Debug|Any CPU.Build.0 = Debug|Any CPU\n"));
    }
    out.push_str("\tEndGlobalSection\nEndGlobal\n");
    out
}

/// The newest SDK major version `dotnet --list-sdks` reports.
fn host_major() -> Result<u32, String> {
    let missing = "extractor:lsp-csharp runs csharp-ls on the host's .NET SDK, so `dotnet` (10 or later) must be on PATH";
    let out = Command::new("dotnet").arg("--list-sdks").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1").env("DOTNET_NOLOGO", "1").output().map_err(|e| format!("dotnet: {e}: {missing}"))?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split('.').next()?.trim().parse::<u32>().ok())
        .max()
        .ok_or_else(|| format!("dotnet --list-sdks lists no SDK: {missing}"))
}

/// The layout of the tree at `root`, from its project files, for `files`.
pub fn read_layout(root: &Path, files: &[String]) -> Result<Layout, String> {
    let mut projects = Vec::new();
    for p in crate::all_files(root)?.iter().filter(|p| p.ends_with(".csproj") && !p.split('/').any(|d| d == "bin" || d == "obj")) {
        projects.push((p.clone(), std::fs::read_to_string(root.join(p)).map_err(|e| format!("{p}: {e}"))?));
    }
    Ok(layout(&projects, files))
}

/// Lays out the tree's projects, writes the catch-all and the solution, and
/// restores the catch-all offline.
pub fn setup(root: &Path, files: &[String]) -> Result<Setup, String> {
    let layout = read_layout(root, files)?;
    let major = host_major()?;
    let dir = root.join(SCRATCH_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).map_err(|e| format!("{name}: {e}"));
    let mut loaded = layout.sdk.clone();
    let stray = layout.stray();
    if !stray.is_empty() {
        write("catch-all.csproj", &catch_all(major, &stray, &layout.sdk))?;
        let feed = dir.join("empty-feed");
        std::fs::create_dir_all(&feed).map_err(|e| format!("{}: {e}", feed.display()))?;
        // Without its assets file the catch-all resolves no framework; a
        // failed restore still leaves the tree's own types readable.
        let _ = Command::new("dotnet")
            .args(["restore", "catch-all.csproj", "--source"])
            .arg(&feed)
            .args(["-p:RestoreRecursive=false", "--verbosity", "quiet"])
            .current_dir(&dir)
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("DOTNET_NOLOGO", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        loaded.push(format!("{SCRATCH_DIR}/catch-all.csproj"));
    }
    write("tree.sln", &solution(&loaded))?;
    let sln = dir.join("tree.sln").to_string_lossy().into_owned();
    let settings = json!({ "csharp": { "solutionPathOverride": sln } });
    Ok(Setup { options: settings.clone(), settings, args: vec!["--solution".into(), sln], settle: true, projects: layout.owner, ..Setup::default() })
}

/// The type declarations among a top-level `DocumentSymbol` and, for a
/// namespace, its children.
pub fn symbols(s: &Value, module: &str, lines: &[&str]) -> Vec<Symbol> {
    let Some(l) = listed(s) else { return Vec::new() };
    if matches!(l.kind, NAMESPACE | MODULE | PACKAGE) {
        return s["children"].as_array().into_iter().flatten().flat_map(|c| symbols(c, module, lines)).collect();
    }
    let kind = match l.kind {
        CLASS | STRUCT => Kind::Class,
        INTERFACE => Kind::Interface,
        _ => Kind::Other,
    };
    let exported = words(&text(lines, l.start, l.at)).any(|w| w == "public");
    let decl = Decl { module: module.to_string(), name: l.name.to_string(), kind, exported, lines: Lines::new(l.start.0 as u32, l.end.0 as u32) };
    vec![Symbol { decl, at: l.at, start: l.start }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::listed;

    #[test]
    fn projects_are_sdk_style_or_legacy() {
        assert!(is_sdk_style("<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>"));
        assert!(is_sdk_style("<?xml version=\"1.0\"?>\n<Project>\n  <Sdk Name=\"Microsoft.NET.Sdk\" />\n</Project>"));
        assert!(!is_sdk_style("<?xml version=\"1.0\"?>\n<Project ToolsVersion=\"15.0\" xmlns=\"http://schemas.microsoft.com/developer/msbuild/2003\">\n</Project>"));
    }

    #[test]
    fn files_belong_to_the_deepest_sdk_project() {
        let sdk = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>".to_string();
        let projects = [
            ("src/Shop/Shop.csproj".to_string(), sdk.clone()),
            ("src/Shop/Tests/Tests.csproj".to_string(), sdk),
            ("legacy/Old.csproj".to_string(), "<Project ToolsVersion=\"15.0\"></Project>".to_string()),
        ];
        let files: Vec<String> = ["src/Shop/Cart.cs", "src/Shop/Tests/CartTests.cs", "legacy/Report.cs", "tools/Gen.cs"].map(String::from).into();
        let l = layout(&projects, &files);
        assert_eq!(l.sdk, ["src/Shop/Shop.csproj", "src/Shop/Tests/Tests.csproj"]);
        assert_eq!(l.legacy, ["legacy/Old.csproj"]);
        assert_eq!(l.owner["src/Shop/Cart.cs"], "src/Shop/Shop.csproj");
        assert_eq!(l.owner["src/Shop/Tests/CartTests.cs"], "src/Shop/Tests/Tests.csproj");
        assert_eq!(l.stray(), ["legacy/Report.cs", "tools/Gen.cs"], "a legacy project's files and files of no project");
    }

    #[test]
    fn the_catch_all_is_written_exactly() {
        assert_eq!(
            catch_all(10, &["src/Legacy/Report.cs"], &["src/Shop/Shop.csproj".to_string()]),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net10.0</TargetFramework>
    <LangVersion>latest</LangVersion>
    <OutputType>Library</OutputType>
    <EnableDefaultCompileItems>false</EnableDefaultCompileItems>
    <ImplicitUsings>disable</ImplicitUsings>
    <Nullable>disable</Nullable>
    <AllowUnsafeBlocks>true</AllowUnsafeBlocks>
    <DefineConstants></DefineConstants>
  </PropertyGroup>
  <ItemGroup>
    <Compile Include="../src/Legacy/Report.cs" />
  </ItemGroup>
  <ItemGroup>
    <ProjectReference Include="../src/Shop/Shop.csproj" />
  </ItemGroup>
</Project>
"#
        );
        assert!(!catch_all(10, &["a&b.cs"], &[]).contains("ProjectReference"));
        assert!(catch_all(10, &["a&b.cs"], &[]).contains("../a&amp;b.cs"));
    }

    #[test]
    fn the_solution_lists_the_loaded_projects() {
        let sln = solution(&["src/Shop/Shop.csproj".to_string(), ".taggart/catch-all.csproj".to_string()]);
        assert!(sln.contains("= \"Shop\", \"..\\src\\Shop\\Shop.csproj\", \"{"), "{sln}");
        assert!(sln.contains("= \"catch-all\", \"catch-all.csproj\", \"{"), "{sln}");
        assert_eq!(guid("x"), guid("x"));
    }

    #[test]
    fn types_are_taken_inside_namespaces() {
        let lines = ["namespace Shop.Billing;", "public interface ILedger {}", "internal sealed class Memory : ILedger {", "  public class Nested {}", "}", "public enum Mode { A }"];
        let mut ns = listed("Shop.Billing", NAMESPACE, [0, 0, 5, 22], [0, 10]);
        let mut memory = listed("Memory", CLASS, [2, 0, 4, 1], [2, 22]);
        memory["children"] = json!([listed("Nested", CLASS, [3, 2, 3, 24], [3, 15])]);
        ns["children"] = json!([listed("ILedger", INTERFACE, [1, 0, 1, 27], [1, 17]), memory, listed("Mode", 10, [5, 0, 5, 22], [5, 12])]);
        let got: Vec<_> = symbols(&ns, "Billing.cs", &lines).into_iter().map(|s| (s.decl.name, s.decl.kind, s.decl.exported)).collect();
        assert_eq!(
            got,
            [("ILedger".to_string(), Kind::Interface, true), ("Memory".to_string(), Kind::Class, false), ("Mode".to_string(), Kind::Other, true)],
            "a nested type is not taken"
        );
    }
}
