//! How the testkit's `cs-shop` tree becomes compilations, which needs no
//! .NET SDK: the end-to-end test that does is in the testkit.

use std::path::Path;

use taggart_lsp_extractor::csharp::{catch_all, read_layout, CATCH_ALL};
use taggart_lsp_extractor::{source_files, Language};

#[test]
fn cs_shop_has_one_sdk_project_and_a_catch_all() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taggart-testkit/fixtures/cs-shop");
    let files = source_files(&root, Language::CSharp).unwrap();
    assert_eq!(files, ["legacy/Invoice.cs", "src/Shop/Billing/Ledger.cs", "src/Shop/Checkout/Cart.cs", "tools/Report.cs"], "obj/ is never read");
    let l = read_layout(&root, &files).unwrap();
    assert_eq!(l.sdk, ["src/Shop/Shop.csproj"]);
    assert_eq!(l.legacy, ["legacy/Old.csproj"], "no Sdk: not loaded");
    assert_eq!(l.owner["src/Shop/Billing/Ledger.cs"], "src/Shop/Shop.csproj");
    assert_eq!(l.owner["legacy/Invoice.cs"], CATCH_ALL, "a legacy project's file");
    assert_eq!(l.stray(), ["legacy/Invoice.cs", "tools/Report.cs"]);
    assert_eq!(
        catch_all(10, &l.stray(), &l.sdk),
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
    <Compile Include="../legacy/Invoice.cs" />
    <Compile Include="../tools/Report.cs" />
  </ItemGroup>
  <ItemGroup>
    <ProjectReference Include="../src/Shop/Shop.csproj" />
  </ItemGroup>
</Project>
"#
    );
}
