mod cache;
mod pagination;
mod renderer;

use errors::{Context as _, Result, bail};
use serde_json::Value as JsonValue;
use tera::{Context, Tera, Value};

pub use cache::RenderCache;
pub use pagination::{Pager, Paginator};
pub use renderer::{FeedInput, Renderer};

// TODO: add a custom default theme?

const DEFAULT_TPL: &str = include_str!("default_tpl.html");
const STRIPPED_TERA_CONTEXT_VAR: &str = "__tera_context_stripped";
const CONTENT_FIELD_NAME: &str = "content";
const CONTEXT_KEYS_TEMPLATE_NAME: &str = "__zola_internal/context_keys.txt";
const CONTEXT_KEYS_TEMPLATE_CONTENT: &str = "{{ __zola_internal_missing_context_variable }}";
const AVAILABLE_VARIABLES_MARKER: &str = "Available variables: ";

macro_rules! render_default_tpl {
    ($filename: expr, $url: expr) => {{
        let mut context = Context::new();
        context.insert("filename", $filename);
        context.insert("url", $url);
        Tera::one_off(DEFAULT_TPL, &context, true).map_err(std::convert::Into::into)
    }};
}

fn strip_content_fields(value: &mut JsonValue) {
    match value {
        JsonValue::Object(map) => {
            map.remove(CONTENT_FIELD_NAME);
            for nested_value in map.values_mut() {
                strip_content_fields(nested_value);
            }
        }
        JsonValue::Array(values) => {
            for nested_value in values {
                strip_content_fields(nested_value);
            }
        }
        _ => {}
    }
}

fn extract_context_keys_from_error(error_message: &str) -> Vec<String> {
    let Some((_, after_marker)) = error_message.split_once(AVAILABLE_VARIABLES_MARKER) else {
        return vec![];
    };

    let available_vars_line = after_marker.lines().next().unwrap_or_default();
    available_vars_line
        .split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn context_to_json(context: &Context) -> Result<JsonValue> {
    let mut tera = Tera::default();
    tera.add_raw_template(CONTEXT_KEYS_TEMPLATE_NAME, CONTEXT_KEYS_TEMPLATE_CONTENT)
        .context("Failed to compile internal context key template")?;

    // Tera's Context API does not expose iteration over top-level keys.
    // Trigger a controlled undefined-variable error and reuse its key list.
    let render_error = tera
        .render(CONTEXT_KEYS_TEMPLATE_NAME, context)
        .expect_err("internal context-key template must fail on missing variable")
        .to_string();
    let keys = extract_context_keys_from_error(&render_error);

    let mut json_map = serde_json::Map::new();
    for key in keys {
        if let Some(value) = context.get(&key) {
            json_map.insert(
                key,
                serde_json::to_value(value).context("Failed to serialize context value as JSON")?,
            );
        }
    }

    Ok(JsonValue::Object(json_map))
}

fn build_stripped_tera_context(context: &Context) -> Result<Value> {
    let mut context_value = context_to_json(context)?;
    strip_content_fields(&mut context_value);
    let stripped_context_dump = serde_json::to_string_pretty(&context_value)
        .context("Failed to serialize stripped context")?;
    Ok(Value::safe_string(&stripped_context_dump))
}

pub(crate) fn render_template(name: &str, tera: &Tera, context: Context) -> Result<String> {
    // First check if the template exists
    if tera.get_template(name).is_none() {
        // Template not found - use fallback for known types
        return match name {
            "index.html" | "section.html" => render_default_tpl!(
                name,
                "https://www.getzola.org/documentation/templates/pages-sections/#section-variables"
            ),
            "page.html" => render_default_tpl!(
                name,
                "https://www.getzola.org/documentation/templates/pages-sections/#page-variables"
            ),
            "single.html" | "list.html" => render_default_tpl!(
                name,
                "https://www.getzola.org/documentation/templates/taxonomies/"
            ),
            _ => bail!("Template `{}` not found", name),
        };
    }

    let mut context = context;

    let stripped_context = build_stripped_tera_context(&context)?;
    context.insert_value(STRIPPED_TERA_CONTEXT_VAR, stripped_context);

    // Template exists, render it and propagate any errors
    tera.render(name, &context).map_err(Into::into)
}

pub fn render_anchor_link(tera: &Tera, id: &str, level: u32, lang: &str) -> Result<String> {
    let mut context = Context::new();
    context.insert("id", id);
    context.insert("level", &level);
    context.insert("lang", lang);
    tera.render("anchor-link.html", &context).context("Failed to render anchor link template")
}

pub fn render_summary_cutoff(tera: &Tera, summary: &str, lang: &str) -> Result<String> {
    let mut context = Context::new();
    context.insert("summary", summary);
    context.insert("lang", lang);
    tera.render("summary-cutoff.html", &context).context("Failed to render summary cutoff template")
}

#[cfg(test)]
mod tests {
    use super::{build_stripped_tera_context, render_template};
    use tera::{Context, Tera};

    #[test]
    fn can_build_stripped_context_dump() {
        let mut context = Context::new();
        context.insert("title", "hello");
        context.insert("content", "root content");
        context.insert(
            "nested",
            &serde_json::json!({
                "keep": "value",
                "content": "nested content",
                "items": [
                    { "content": "list content", "id": 1 },
                    { "id": 2 }
                ]
            }),
        );

        let stripped = build_stripped_tera_context(&context).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(stripped.as_str().unwrap()).unwrap();

        assert_eq!(parsed.pointer("/title"), Some(&serde_json::json!("hello")));
        assert_eq!(parsed.pointer("/content"), None);
        assert_eq!(parsed.pointer("/nested/content"), None);
        assert_eq!(parsed.pointer("/nested/items/0/content"), None);
        assert_eq!(parsed.pointer("/nested/items/0/id"), Some(&serde_json::json!(1)));
    }

    #[test]
    fn stripped_context_available_through_include() {
        let mut tera = Tera::default();
        tera.add_raw_templates(vec![
            ("main.txt", "{% include \"partial.txt\" %}"),
            ("partial.txt", "{{ __tera_context_stripped }}"),
        ])
        .unwrap();

        let mut context = Context::new();
        context.insert("title", "hello");
        context.insert("content", "top-level content");
        context.insert("nested", &serde_json::json!({ "content": "nested", "keep": true }));

        let rendered = render_template("main.txt", &tera, context).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();

        assert_eq!(parsed.pointer("/title"), Some(&serde_json::json!("hello")));
        assert_eq!(parsed.pointer("/content"), None);
        assert_eq!(parsed.pointer("/nested/content"), None);
        assert_eq!(parsed.pointer("/nested/keep"), Some(&serde_json::json!(true)));
    }

    #[test]
    fn stripped_context_is_safe_in_html_templates() {
        let mut tera = Tera::default();
        tera.add_raw_template("main.html", "{{ __tera_context_stripped }}").unwrap();

        let mut context = Context::new();
        context.insert("title", "hello");

        let rendered = render_template("main.html", &tera, context).unwrap();
        assert!(rendered.contains("\"title\""));
        assert!(!rendered.contains("&quot;"));
    }
}
