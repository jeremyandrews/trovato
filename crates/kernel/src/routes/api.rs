//! The kernel's JSON API convention: one versioned prefix, one document.
//!
//! Every kernel JSON endpoint is declared through [`ApiRoutes`], which takes
//! the handler and its OpenAPI description together. The same value mounts
//! the route under [`PREFIX`] (`/api/v1`) with the `x-api-version` header, and
//! lists it in `/api/v1/openapi.json`, so the document is generated from the
//! router rather than kept beside it.
//!
//! A route declared with [`ApiRoutes::tool`] is an adapter: it names a tool of
//! the registry, maps the path, the query and the body onto the tool's input
//! and calls [`crate::tools::invoke`] with the `api` channel. It holds no
//! access check, validation or write. The router guard
//! (`tests/tools_surface_guard_test.rs`) fails on a route under `/api/` that is
//! neither an adapter nor listed in [`crate::tools::surface_allowlist`]. The
//! unversioned `/api/...` aliases are gone.
//!
//! Plugin routes (`api` menu entries) are not declared here and keep their
//! paths; [`super::route_metadata`] lists them beside these.

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Method, Request},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{MethodFilter, MethodRouter, on},
};

use super::route_metadata::{ParamMeta, RouteMetadata};
use crate::routes::routing::Erase;
use crate::state::AppState;

/// The prefix every kernel JSON endpoint is served under.
pub const PREFIX: &str = "/api/v1";

/// How an adapter maps a request onto a tool's input.
///
/// The body (a JSON object, when there is one) is the base; `path` copies a
/// path parameter into an input field, `query` copies a query parameter, and
/// `preview` names a boolean body field that asks for a description instead of
/// the call (`Mode::Describe`).
#[derive(Debug, Clone, Copy)]
pub struct ToolBinding {
    /// The registered tool the route calls.
    pub tool: &'static str,
    /// `(path parameter, input field)`.
    pub path: &'static [(&'static str, &'static str)],
    /// `(query parameter, input field, kind)`.
    pub query: &'static [(&'static str, &'static str, QueryKind)],
    /// A body field that, when true, describes instead of executing.
    pub preview: Option<&'static str>,
}

/// How a query parameter becomes a JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// A string.
    Text,
    /// `true` or `1`.
    Flag,
    /// Repeatable: an array of strings.
    List,
}

impl ToolBinding {
    /// A binding for `tool` with no mapping beyond the body.
    pub const fn new(tool: &'static str) -> Self {
        Self {
            tool,
            path: &[],
            query: &[],
            preview: None,
        }
    }
}

/// The OpenAPI description of one route, declared beside it.
#[derive(Debug, Clone)]
pub struct Doc {
    summary: String,
    description: Option<String>,
    query: Vec<ParamMeta>,
    response_type: &'static str,
}

/// Start the description of a route with its one-line summary.
pub fn doc(summary: &str) -> Doc {
    Doc {
        summary: summary.to_string(),
        description: None,
        query: Vec::new(),
        response_type: "application/json",
    }
}

impl Doc {
    /// An optional query parameter.
    pub fn query(mut self, name: &str, description: &str) -> Self {
        self.query.push(param(name, "query", false, description));
        self
    }

    /// A required query parameter.
    pub fn required(mut self, name: &str, description: &str) -> Self {
        self.query.push(param(name, "query", true, description));
        self
    }

    /// The four pagination parameters every list takes
    /// ([`crate::pagination::PageParams`]).
    pub fn paged(self, default: i64, max: i64) -> Self {
        self.query("page", "Page number, from 1 (default 1)")
            .query(
                "per_page",
                &format!("Entries per page (default {default}, max {max})"),
            )
            .query("limit", "Alias of per_page")
            .query("offset", "Entries to skip; alias of page")
    }

    /// A longer description.
    pub fn describe(mut self, description: &str) -> Self {
        self.description = Some(description.to_string());
        self
    }

    /// The route answers with a server-sent event stream.
    pub fn stream(mut self) -> Self {
        self.response_type = "text/event-stream";
        self
    }
}

fn param(name: &str, location: &str, required: bool, description: &str) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        location: location.to_string(),
        required,
        description: description.to_string(),
    }
}

/// A set of kernel JSON routes and their descriptions.
#[must_use]
pub struct ApiRoutes {
    tag: &'static str,
    plugin: Option<&'static str>,
    v1: Router<AppState>,
    docs: Vec<RouteMetadata>,
    children: Vec<ApiRoutes>,
}

impl ApiRoutes {
    /// An empty set whose routes are grouped under `tag` in the document.
    pub fn new(tag: &'static str) -> Self {
        Self {
            tag,
            plugin: None,
            v1: Router::new(),
            docs: Vec::new(),
            children: Vec::new(),
        }
    }

    /// `GET` `path` (relative to [`PREFIX`]).
    pub fn get<H, T>(self, path: &str, handler: H, doc: Doc) -> Self
    where
        H: Erase<T, AppState>,
        T: 'static,
    {
        self.route(
            Method::GET,
            path,
            on(MethodFilter::GET, handler.erased()),
            doc,
        )
    }

    /// `POST` `path` (relative to [`PREFIX`]).
    pub fn post<H, T>(self, path: &str, handler: H, doc: Doc) -> Self
    where
        H: Erase<T, AppState>,
        T: 'static,
    {
        self.route(
            Method::POST,
            path,
            on(MethodFilter::POST, handler.erased()),
            doc,
        )
    }

    /// `PUT` `path` (relative to [`PREFIX`]).
    pub fn put<H, T>(self, path: &str, handler: H, doc: Doc) -> Self
    where
        H: Erase<T, AppState>,
        T: 'static,
    {
        self.route(
            Method::PUT,
            path,
            on(MethodFilter::PUT, handler.erased()),
            doc,
        )
    }

    /// `DELETE` `path` (relative to [`PREFIX`]).
    pub fn delete<H, T>(self, path: &str, handler: H, doc: Doc) -> Self
    where
        H: Erase<T, AppState>,
        T: 'static,
    {
        self.route(
            Method::DELETE,
            path,
            on(MethodFilter::DELETE, handler.erased()),
            doc,
        )
    }

    /// A route whose method router is built by the caller, for one that
    /// carries a layer of its own (a body limit). `method` must be the one
    /// `route` answers; the served-paths test requests every listed path with
    /// its listed method.
    pub fn route(
        self,
        method: Method,
        path: &str,
        route: MethodRouter<AppState>,
        doc: Doc,
    ) -> Self {
        self.declare(method, path, route, doc, None)
    }

    /// A route that is an adapter over the tool `binding` names: the only
    /// kind of kernel JSON route besides the allowlisted surfaces.
    ///
    /// # Panics
    ///
    /// At startup, when `method` is one Axum cannot route, or when the
    /// binding and the documentation name different query parameters.
    #[allow(clippy::expect_used)] // a startup declaration, documented under Panics
    pub fn tool(self, method: Method, path: &str, binding: ToolBinding, doc: Doc) -> Self {
        let tool = binding.tool;
        // The two declarations of a query parameter (the binding and the
        // documentation) must name the same parameters.
        let bound: Vec<&str> = binding.query.iter().map(|(p, _, _)| *p).collect();
        let documented: Vec<&str> = doc.query.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            bound, documented,
            "the query parameters of `{tool}` are bound and documented differently"
        );
        let path_fields: Vec<String> = binding.path.iter().map(|(_, f)| (*f).to_string()).collect();
        let preview = binding.preview.map(str::to_string);

        let filter = MethodFilter::try_from(method.clone())
            .expect("an adapter answers a method Axum can route");
        let route = super::api_tools::adapter(filter, binding);
        let mut this = self.declare(method, path, route, doc, Some(tool));
        if let Some(last) = this.docs.last_mut() {
            last.path_fields = path_fields;
            last.preview = preview;
        }
        this
    }

    fn declare(
        mut self,
        method: Method,
        path: &str,
        route: MethodRouter<AppState>,
        doc: Doc,
        tool: Option<&'static str>,
    ) -> Self {
        assert!(
            path.starts_with('/') && !path.starts_with(PREFIX),
            "API paths are declared relative to {PREFIX}: {path}"
        );
        let path_params: Vec<ParamMeta> = path
            .split('/')
            .filter_map(|seg| seg.strip_prefix('{')?.strip_suffix('}'))
            .map(|name| param(name, "path", true, ""))
            .collect();
        let parameters: Vec<ParamMeta> = path_params.into_iter().chain(doc.query).collect();
        let versioned = format!("{PREFIX}{path}");
        self.v1 = self.v1.route(path, route);
        self.docs.push(RouteMetadata {
            method: method.to_string(),
            path: versioned,
            summary: doc.summary,
            parameters,
            response_type: doc.response_type.to_string(),
            tags: vec![self.tag.to_string()],
            deprecated: false,
            description: doc.description,
            tool: tool.map(str::to_string),
            path_fields: vec![],
            preview: None,
        });
        self
    }

    /// Serve these routes only while `plugin` is enabled: 404 otherwise, as
    /// [`super::gated_plugin_routes`] answers for the plugin's other routes.
    pub fn plugin(mut self, plugin: &'static str) -> Self {
        self.plugin = Some(plugin);
        let note = format!("Served while the `{plugin}` plugin is enabled.");
        for doc in &mut self.docs {
            doc.description = Some(match doc.description.take() {
                Some(text) => format!("{text} {note}"),
                None => note.clone(),
            });
        }
        self
    }

    /// Add another set's routes. Its tag and plugin gate stay with its own
    /// routes.
    pub fn merge(mut self, other: ApiRoutes) -> Self {
        self.children.push(other);
        self
    }

    /// The routes' OpenAPI descriptions: each versioned path.
    pub fn docs(&self) -> Vec<RouteMetadata> {
        let mut docs = self.docs.clone();
        for child in &self.children {
            docs.extend(child.docs());
        }
        docs
    }

    /// The router: every route under [`PREFIX`] with the version header,
    /// each behind its set's plugin gate.
    pub fn into_router(self, state: &AppState) -> Router<AppState> {
        let v1 = self.routers(state);
        Router::new().nest(PREFIX, v1.layer(axum::middleware::from_fn(api_version)))
    }

    /// The versioned routes (relative to [`PREFIX`]), gated.
    fn routers(self, state: &AppState) -> Router<AppState> {
        let plugin = self.plugin;
        let gate = |router: Router<AppState>| match plugin {
            Some(plugin) => router.route_layer(axum::middleware::from_fn_with_state(
                (state.clone(), plugin),
                plugin_gate,
            )),
            None => router,
        };
        let mut v1 = if self.docs.is_empty() {
            self.v1
        } else {
            gate(self.v1)
        };
        for child in self.children {
            v1 = v1.merge(child.routers(state));
        }
        v1
    }
}

/// 404 unless `plugin` is enabled.
async fn plugin_gate(
    State((state, plugin)): State<(AppState, &'static str)>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if state.is_plugin_enabled(plugin) {
        next.run(req).await
    } else if state.is_network_enabled(plugin) {
        // Enabled, but not run by this site (hosted tenancy part 10): the
        // answer of a path nothing serves, naming no plugin.
        crate::routes::helpers::render_not_found()
    } else {
        crate::error::AppError::with_status(
            axum::http::StatusCode::NOT_FOUND,
            format!("Plugin '{plugin}' is not enabled."),
        )
        .into_response()
    }
}

/// Mark every versioned answer with the API version.
async fn api_version(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("x-api-version", HeaderValue::from_static("1"));
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::future::{Ready, ready};

    use tower::ServiceExt;

    use super::*;
    use crate::routes::routing;

    /// A handler with a future of its own type, not the box axum gives a
    /// function's.
    #[derive(Clone)]
    struct Fixed;

    impl<S> axum::handler::Handler<(), S> for Fixed {
        type Future = Ready<Response>;

        fn call(self, _request: Request<Body>, _state: S) -> Self::Future {
            ready("fixed".into_response())
        }
    }

    #[test]
    fn every_method_takes_any_axum_handler() {
        let docs = ApiRoutes::new("test")
            .get("/fixed", Fixed, doc("get"))
            .post("/fixed", Fixed, doc("post"))
            .put("/fixed", Fixed, doc("put"))
            .delete("/fixed", Fixed, doc("delete"))
            .docs();
        let methods: Vec<&str> = docs.iter().map(|route| route.method.as_str()).collect();
        assert_eq!(methods, ["GET", "POST", "PUT", "DELETE"]);
    }

    #[tokio::test]
    async fn an_erased_handler_answers_as_itself() {
        // Called without a router: the route guards read the sources, and would
        // take a path registered here for one the kernel serves.
        let first: MethodRouter = routing::get(Fixed).put(Fixed.erased());
        let second: MethodRouter = routing::post(Fixed).delete(async || "function");
        for (routes, method, answer) in [
            (&first, Method::GET, "fixed"),
            (&first, Method::PUT, "fixed"),
            (&second, Method::POST, "fixed"),
            (&second, Method::DELETE, "function"),
        ] {
            let request = Request::builder()
                .method(method.clone())
                .body(Body::empty())
                .unwrap();
            let response = routes.clone().oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(response.into_body(), 100)
                .await
                .unwrap();
            assert_eq!(body, answer.as_bytes(), "{method}");
        }
    }
}
