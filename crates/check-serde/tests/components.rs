#![cfg(feature = "check")]

use std::collections::HashMap;

use check_core::modules::MemFiles;
use check_serde::{Data, Error, data_and_components};

const SCHEMA: &str = "namespace ui

enum Size {
  Fill
  Px(Float)
}

interface Element {}

class Box: Element {
  let id: String = \"\"
  let width: Size? = None
  let children: Element[] = []
}

class Text: Element {
  let text: String = \"\"
}

class Tabs: Element {
  let pages: Element[] = []
}

class Names: Element {
  let names: Map<String, String> = [=]
}

class Checked: Element {
  let size: Float
  let inside: Element[] = []
  init { if this.size < 0.0 { panic(\"negative\") } }
}

func double(n: Int) -> Int { n * 2 }
";

const ROW: &str = "namespace ui

<Script>
  class Row: Element {
    let title: String
    let width: Size? = None
    let children: Element[] = []
  }
</Script>

<Box width={width}>
  <Text>{title}</Text>
  {children}
</Box>
";

fn read(components: &[(&str, &str)], page: &str) -> Result<(Data, HashMap<String, Data>), Error> {
    let mut files = HashMap::from([("ui/ui.check".to_string(), SCHEMA.to_string())]);
    for (name, text) in components {
        files.insert(format!("ui/{name}.cmlx"), text.to_string());
    }
    data_and_components(
        &MemFiles(files),
        "ui/",
        "page",
        "page.cml",
        page,
        "ui.Element",
    )
}

fn field<'a>(data: &'a Data, name: &str) -> &'a Data {
    let Data::Named {
        field_names: Some(names),
        fields,
        ..
    } = data
    else {
        panic!("{data:?} has no named fields")
    };
    &fields[names.iter().position(|n| n == name).unwrap()]
}

fn items(data: &Data) -> &[Data] {
    let Data::List(items) = data else {
        panic!("{data:?} isn't a list")
    };
    items
}

fn component(script: &str, body: &str) -> String {
    format!("namespace ui\n<Script>{script}</Script>\n{body}")
}

fn refused(name: &str, text: &str, code: &str) {
    match read(&[(name, text)], "<Box/>") {
        Err(e @ Error::Check { .. }) => {
            let error = e.to_string();
            assert!(error.contains(&format!("error[{code}]")), "{error}");
        }
        Err(e) => panic!("{e}"),
        Ok(read) => panic!("expected {code}, got {read:?}"),
    }
}

fn param(name: &str) -> Data {
    Data::Param(name.into())
}

#[test]
fn a_component_is_used_like_a_built_in_class() {
    let page = "<Box><Row title=\"Flying\"><Text>a</Text></Row></Box>";
    let (page, _) = read(&[("Row", ROW)], page).unwrap();
    let row = &items(field(&page, "children"))[0];
    assert!(matches!(row, Data::Named { name: Some(n), .. } if n == "Row"));
    assert_eq!(*field(row, "title"), Data::Str("Flying".into()));
    assert_eq!(*field(row, "width"), Data::None);
    assert_eq!(items(field(row, "children")).len(), 1);
}

#[test]
fn a_use_with_a_wrong_or_missing_parameter_is_an_error() {
    for (page, code) in [
        ("<Row/>", "wrong_arguments"),
        ("<Row title=5/>", "type_mismatch"),
        ("<Row title=\"a\" colour=5/>", "unknown_argument"),
    ] {
        let error = read(&[("Row", ROW)], page).unwrap_err().to_string();
        assert!(error.contains(&format!("error[{code}]")), "{error}");
    }
}

#[test]
fn a_components_markup_keeps_its_parameters_unfilled() {
    let (_, components) = read(&[("Row", ROW)], "<Box/>").unwrap();
    let body = &components["Row"];
    assert_eq!(*field(body, "width"), param("width"));
    let children = items(field(body, "children"));
    assert_eq!(*field(&children[0], "text"), param("title"));
    assert_eq!(children[1], param("children"));
}

#[test]
fn a_component_passes_its_parameters_to_another() {
    let outer = component(
        "class Outer: Element { let name: String\n let inside: Element[] = [] }",
        "<Row title={name}>{inside}</Row>",
    );
    let (_, components) = read(&[("Row", ROW), ("Outer", &outer)], "<Box/>").unwrap();
    let body = &components["Outer"];
    assert_eq!(*field(body, "title"), param("name"));
    assert_eq!(items(field(body, "children")), [param("inside")]);
}

#[test]
fn a_list_parameter_fills_a_field_tag() {
    let book = component(
        "class Book: Element { let pages: Element[] = [] }",
        "<Tabs><pages><Text>first</Text>{pages}</pages></Tabs>",
    );
    let (_, components) = read(&[("Book", &book)], "<Box/>").unwrap();
    assert_eq!(
        items(field(&components["Book"], "pages"))[1],
        param("pages")
    );
}

#[test]
fn a_parameter_works_inside_a_variant() {
    let wide = component(
        "class Wide: Element { let size: Float }",
        "<Box width=Px({size})/>",
    );
    let (_, components) = read(&[("Wide", &wide)], "<Box/>").unwrap();
    let Data::Some(width) = field(&components["Wide"], "width") else {
        panic!("{components:?}")
    };
    assert!(matches!(&**width, Data::Named { fields, .. } if *fields == [param("size")]));
}

#[test]
fn a_component_holds_only_fixed_values_and_parameters() {
    let one = "class A: Element { let n: Int = 1\n let t: String = \"\" }";
    for body in [
        "<Text>{t}: on</Text>",
        "<Text>{double(n)}</Text>",
        "<Text text={t + t}/>",
        "<Text text=\"{t}!\"/>",
        "<Box width=Px(double(2))/>",
        "<Box><Text text=[t][0]/></Box>",
        "<Names names=[\"a\" = \"{t}{t}\"]/>",
        "<Names names=[\"a\" = \"{double(2)}\"]/>",
    ] {
        refused("A", &component(one, body), "code_in_component");
    }
    for default in ["Int = double(2)", "String = \"{double(2)}\""] {
        let computed = format!("class A: Element {{ let n: {default} }}");
        refused("A", &component(&computed, "<Box/>"), "code_in_component");
    }
}

#[test]
fn a_parameter_cant_reach_a_class_with_an_init() {
    let script = "class A: Element { let n: Float\n let t: String = \"\" }";
    for body in [
        "<Checked size={n}/>",
        "<Box><Checked size=1.0><inside><Text>{t}</Text></inside></Checked></Box>",
    ] {
        refused("A", &component(script, body), "code_in_component");
    }
    let fixed = component(script, "<Box><Checked size=1.0/><Text>{t}</Text></Box>");
    assert!(read(&[("A", &fixed)], "<Box/>").is_ok());
}

#[test]
fn a_parameter_works_as_a_map_value() {
    let text = component(
        "class A: Element { let t: String }",
        "<Names names=[\"a\" = {t}]/>",
    );
    let (_, components) = read(&[("A", &text)], "<Box/>").unwrap();
    let Data::Map(entries) = field(&components["A"], "names") else {
        panic!("{components:?}")
    };
    assert_eq!(entries[0].1, param("t"));
}

#[test]
fn a_component_has_one_outermost_tag() {
    let script = "class A: Element { let inside: Element[] = [] }";
    for body in ["", "<Box/><Box/>", "{inside}"] {
        refused("A", &component(script, body), "bad_component");
    }
}

#[test]
fn a_components_name_starts_with_a_capital() {
    let text = component("class row: Element { let t: String }", "<Box/>");
    refused("row", &text, "bad_component");
}

#[test]
fn a_parameter_must_fit_where_it_goes() {
    let text = component("class A: Element { let n: Int }", "<Box width={n}/>");
    refused("A", &text, "type_mismatch");
    let text = component("class A: Element { let n: Int }", "<Text>{m}</Text>");
    refused("A", &text, "unknown_name");
}

#[test]
fn a_script_holds_one_class_of_fields_named_like_the_file() {
    for script in [
        "",
        "class B: Element { let t: String }",
        "class A { let t: String }",
        "class A: Element { let t: String }\nfunc f() -> Int { 1 }",
        "class A: Element { let t: String\n func f() -> Int { 1 } }",
        "class A: Element { let t: String\n init { } }",
        "import \"other/\"\nclass A: Element { let t: String }",
    ] {
        refused("A", &component(script, "<Box/>"), "bad_component");
    }
}

#[test]
fn a_component_cant_take_a_name_its_unit_has() {
    let text = component("class Size: Element { let t: String }", "<Box/>");
    refused("Size", &text, "duplicate_name");
}

#[test]
fn a_component_isnt_a_value() {
    let files = HashMap::from([("ui/ui.check".to_string(), SCHEMA.to_string())]);
    let error = data_and_components(
        &MemFiles(files),
        "ui/",
        "page",
        "Row.cmlx",
        ROW,
        "ui.Element",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("error[component_not_data]"), "{error}");
}
