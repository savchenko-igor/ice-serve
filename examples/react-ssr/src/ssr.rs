use std::{cell::RefCell, sync::Once, time::Instant};

pub struct Rendered {
    pub html: String,
    pub warmup_ms: Option<f64>,
    pub render_ms: f64,
}

impl Rendered {
    pub fn server_timing(&self) -> String {
        let mut value = format!("ssr;dur={:.3}", self.render_ms);
        if let Some(warmup) = self.warmup_ms {
            value.push_str(&format!(", ssr-warmup;dur={warmup:.3}"));
        }
        value
    }
}

pub fn init_v8() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        v8::icu::set_common_data_74(deno_core_icudata::ICU_DATA).expect("cannot load ICU data");

        let platform = v8::new_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

pub fn warm_up(bundle: &str, sample_props: &str) -> Result<f64, String> {
    let started = Instant::now();
    render(bundle, sample_props)?;
    Ok(elapsed_ms(started))
}

pub fn render(bundle: &str, props_json: &str) -> Result<Rendered, String> {
    RENDERER.with(|cell| {
        let mut slot = cell.borrow_mut();

        let mut warmup_ms = None;
        if slot.is_none() {
            let started = Instant::now();
            *slot = Some(Renderer::new(bundle)?);
            warmup_ms = Some(elapsed_ms(started));
        }
        let renderer = slot.as_mut().expect("renderer is initialized above");

        let started = Instant::now();
        let html = renderer.render(props_json)?;
        Ok(Rendered { html, warmup_ms, render_ms: elapsed_ms(started) })
    })
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

struct Renderer {
    context: v8::Global<v8::Context>,
    render_fn: v8::Global<v8::Function>,
    isolate: v8::OwnedIsolate,
}

impl Renderer {
    fn new(bundle: &str) -> Result<Self, String> {
        let mut isolate = v8::Isolate::new(v8::CreateParams::default());

        let (context, render_fn) = {
            let scope = &mut v8::HandleScope::new(&mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let scope = &mut v8::TryCatch::new(scope);

            let code = v8::String::new(scope, bundle).ok_or("SSR bundle is too large")?;
            let script = v8::Script::compile(scope, code, None).ok_or_else(|| exception(scope))?;
            script.run(scope).ok_or_else(|| exception(scope))?;

            let global = context.global(scope);
            let ssr = get(scope, global, "SSR")
                .and_then(|value| value.to_object(scope))
                .ok_or("SSR bundle does not define a global SSR object")?;
            let render = get(scope, ssr, "render").ok_or("SSR.render is missing")?;
            let render = v8::Local::<v8::Function>::try_from(render)
                .map_err(|_| "SSR.render is not a function")?;

            (v8::Global::new(scope, context), v8::Global::new(scope, render))
        };

        Ok(Self { context, render_fn, isolate })
    }

    fn render(&mut self, props_json: &str) -> Result<String, String> {
        let scope = &mut v8::HandleScope::new(&mut self.isolate);
        let context = v8::Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        let scope = &mut v8::TryCatch::new(scope);

        let render = v8::Local::new(scope, &self.render_fn);
        let props = v8::String::new(scope, props_json).ok_or("props are too large")?;
        let this = v8::undefined(scope).into();
        let html = render
            .call(scope, this, &[props.into()])
            .ok_or_else(|| exception(scope))?;
        Ok(html.to_rust_string_lossy(scope))
    }
}

fn get<'s>(
    scope: &mut v8::HandleScope<'s>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    let key = v8::String::new(scope, name)?;
    object.get(scope, key.into()).filter(|value| !value.is_undefined())
}

fn exception(scope: &mut v8::TryCatch<v8::HandleScope>) -> String {
    match scope.exception() {
        Some(error) => error.to_rust_string_lossy(scope),
        None => "JavaScript execution was terminated".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intl_formats_like_a_browser() {
        init_v8();
        let bundle = r#"
            var SSR = { render: function () {
                var esc = function (s) {
                    return s.replace(/[\u00a0\u202f\u2009]/g, function (ch) { return '<U+' + ch.charCodeAt(0).toString(16) + '>'; });
                };
                return esc([
                    new Intl.NumberFormat('de-DE').format(1234567.891),
                    new Date(Date.UTC(2026, 10, 30, 10, 21)).toLocaleString('de-DE', { timeZone: 'UTC', dateStyle: 'long', timeStyle: 'short' }),
                    (0.5).toLocaleString('de-DE', { style: 'percent' }),
                    ['z', '\u{e4}', 'a'].sort(new Intl.Collator('de').compare).join(''),
                ].join(' | '));
            } };
        "#;
        let out = Renderer::new(bundle).and_then(|mut r| r.render("{}"));
        println!("V8:     {}", out.as_deref().unwrap_or("error"));
        assert_eq!(
            out.unwrap(),
            "1.234.567,891 | 30. November 2026 um 10:21 | 50<U+a0>% | a\u{e4}z"
        );
    }
}
