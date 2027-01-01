//! Variable substitution engine
//!
//! This module implements variable substitution for DevContainer configurations following
//! the Development Containers Specification. It supports local environment and workspace
//! path variables for phase 1 implementation.
//!
//! ## Supported Variables
//!
//! - `${localWorkspaceFolder}` - The workspace path as the caller named it (absolutized,
//!   never canonicalized — see [`crate::workspace::absolutize`])
//! - `${localWorkspaceFolderBasename}` - Basename of the workspace path
//! - `${localEnv:VAR}` / `${localEnv:VAR:default}` - Host env var with optional default.
//!   The default is the FIRST segment after the name; anything past it is discarded.
//! - `${env:VAR}` / `${env:VAR:default}` - Alias for `localEnv:` per upstream spec
//! - `${devcontainerId}` - The spec's own computation over the container's identity
//!   labels ([`crate::container::compute_dev_container_id`]): a SHA-256 rendered base-32
//!   and left-padded to 52 digits. Byte-identical to the reference CLI's value, which is
//!   the point of the spec describing a computation at all — the variable names durable
//!   resources such as volumes, so two implementations that disagree split a workspace's
//!   state (#670, #672).
//! - `${containerWorkspaceFolder}` - Container workspace path (available after container start)
//! - `${containerWorkspaceFolderBasename}` - Basename of the container workspace path
//! - `${containerEnv:VAR}` / `${containerEnv:VAR:default}` - Container env var with optional default
//!
//! ## Variable Substitution Workflow
//!
//! The substitution engine follows the workflow outlined in the CLI specification:
//! 1. Parse variable tokens using regex pattern matching
//! 2. Resolve variable values from substitution context
//! 3. Replace tokens with resolved values
//! 4. Track replacements for debug logging
//! 5. Handle unknown variables by leaving tokens unchanged
//! 6. Handle missing environment variables as empty strings
//!
//! ## References
//!
//! This implementation aligns with the variable substitution workflow defined in the
//! CLI specification and follows the Development Containers Specification patterns.

use crate::errors::{ConfigError, DeaconError, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::path::Path;
use std::sync::LazyLock;
use tracing::{debug, instrument};

/// Regular expression pattern for variable substitution tokens
const VARIABLE_PATTERN: &str = r"\$\{([^}]+)\}";

/// [`VARIABLE_PATTERN`], compiled once. Substitution runs for every string of a
/// configuration, in both passes and recursively through object-shaped fields, so
/// compiling the pattern per call dominated its cost (#1088).
static VARIABLE_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(VARIABLE_PATTERN).expect("Variable substitution regex should be valid")
});

/// Maximum recursion depth for nested variable substitution
const MAX_SUBSTITUTION_DEPTH: usize = 5;

/// Substitution options for controlling behavior
#[derive(Debug, Clone)]
pub struct SubstitutionOptions {
    /// Maximum recursion depth for nested substitution
    pub max_depth: usize,
    /// Whether to fail on unresolved variables (strict mode)
    pub strict: bool,
    /// Enable multi-pass resolution for nested variables
    pub enable_nested: bool,
}

impl Default for SubstitutionOptions {
    fn default() -> Self {
        Self {
            max_depth: MAX_SUBSTITUTION_DEPTH,
            strict: false,
            enable_nested: true,
        }
    }
}

/// Substitution context containing values for variable resolution
///
/// `Debug` is implemented by hand and prints the variable NAMES of every map, never
/// the values: `local_env` is the developer's whole host environment, tokens
/// included, and a context recorded as a tracing span field was repeated on every
/// log line of `run-user-commands --log-level trace` (#999).
#[derive(Clone)]
pub struct SubstitutionContext {
    /// Canonical workspace folder path
    pub local_workspace_folder: String,
    /// Host environment variables
    pub local_env: HashMap<String, String>,
    /// Deterministic container ID based on workspace path
    pub devcontainer_id: String,
    /// Container workspace folder path (for in-container execution)
    pub container_workspace_folder: Option<String>,
    /// Container environment variables (for in-container execution)
    pub container_env: Option<HashMap<String, String>>,
    /// Feature-provided variables (for advanced substitution)
    pub feature_vars: HashMap<String, String>,
    /// Template option values (for template variable substitution)
    pub template_options: Option<HashMap<String, String>>,
    /// Whether `${devcontainerId}` should be resolved in this pass.
    ///
    /// The reference CLI only resolves `${devcontainerId}` once a container
    /// identity exists (during `up`/runtime). At config-load /
    /// `read-configuration` time — before any container has been created — the
    /// token is left literal. Defaults to `true` so runtime substitution passes
    /// (which set `devcontainer_id` to a meaningful value) keep resolving it;
    /// `read-configuration`'s pre-container output passes set this to `false`.
    pub resolve_devcontainer_id: bool,
    /// Whether `${localWorkspaceFolder}` / `${localWorkspaceFolderBasename}` should be
    /// resolved in this pass.
    ///
    /// Defaults to `true`: every workspace-anchored pass (`up`, `exec`,
    /// `read-configuration`, …) took a `--workspace-folder` and therefore has a real
    /// answer. `set-up` does NOT — it targets an existing container and never learns a
    /// host workspace — so it sets this to `false` via
    /// [`SubstitutionContext::without_workspace`] and the tokens survive as literals,
    /// which is what the reference CLI emits there (#510).
    pub resolve_workspace_folder_vars: bool,
}

impl std::fmt::Debug for SubstitutionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::redaction::env_var_names;
        f.debug_struct("SubstitutionContext")
            .field("local_workspace_folder", &self.local_workspace_folder)
            .field("local_env", &env_var_names(self.local_env.keys()))
            .field("devcontainer_id", &self.devcontainer_id)
            .field(
                "container_workspace_folder",
                &self.container_workspace_folder,
            )
            .field(
                "container_env",
                &self.container_env.as_ref().map(|e| env_var_names(e.keys())),
            )
            .field("feature_vars", &env_var_names(self.feature_vars.keys()))
            .field(
                "template_options",
                &self
                    .template_options
                    .as_ref()
                    .map(|o| env_var_names(o.keys())),
            )
            .field("resolve_devcontainer_id", &self.resolve_devcontainer_id)
            .field(
                "resolve_workspace_folder_vars",
                &self.resolve_workspace_folder_vars,
            )
            .finish()
    }
}

impl SubstitutionContext {
    /// Create a new substitution context from a workspace path
    ///
    /// This method:
    /// 1. Canonicalizes the workspace path
    /// 2. Captures current environment variables
    /// 3. Generates a deterministic devcontainer ID from workspace path hash
    ///
    /// ## Arguments
    ///
    /// * `workspace_path` - Path to the workspace folder
    ///
    /// ## Returns
    ///
    /// Returns a `SubstitutionContext` with resolved values for variable substitution.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::variable::SubstitutionContext;
    /// use std::path::Path;
    ///
    /// # fn example() -> anyhow::Result<()> {
    /// let context = SubstitutionContext::new(Path::new("/path/to/workspace"))?;
    /// println!("Workspace: {}", context.local_workspace_folder);
    /// println!("Container ID: {}", context.devcontainer_id);
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(workspace_path = %workspace_path.display()))]
    pub fn new(workspace_path: &Path) -> Result<Self> {
        debug!(
            "Creating substitution context for workspace: {}",
            workspace_path.display()
        );

        // Absolutize the workspace path WITHOUT resolving symlinks. `${localWorkspaceFolder}`
        // is spec-defined as the path of the folder *that was opened*
        // (`devcontainerjson-reference.md:157`), and the reference preserves it; deacon used
        // to canonicalize, renaming a symlinked workspace to its real path (#665).
        //
        // The path must still EXIST — an unreadable workspace is a user error worth failing
        // on, and this is the one place that check lived.
        if !workspace_path.exists() {
            debug!(
                "Workspace path does not exist: {}",
                workspace_path.display()
            );
            return Err(DeaconError::Config(ConfigError::Validation {
                message: format!(
                    "Invalid workspace path '{}': no such file or directory",
                    workspace_path.display(),
                ),
            }));
        }
        let canonical_path = crate::workspace::absolutize(workspace_path);

        let local_workspace_folder = canonical_path.to_string_lossy().to_string();

        // Capture environment variables
        let local_env: HashMap<String, String> = env::vars().collect();

        // Generate deterministic devcontainer ID. From the LABEL form of the workspace path,
        // not from `local_workspace_folder` — `${localWorkspaceFolder}` must stay the path
        // the user opened (spec `devcontainerjson-reference.md:157`), while the id is a hash
        // of label values and those are normalized (#682). Off Windows the two strings are
        // identical.
        let devcontainer_id =
            Self::generate_devcontainer_id(&crate::label_path::for_path(workspace_path));

        debug!(
            "Created substitution context - workspace: {}, devcontainer_id: {}",
            local_workspace_folder, devcontainer_id
        );

        Ok(Self {
            local_workspace_folder,
            local_env,
            devcontainer_id,
            container_workspace_folder: None,
            container_env: None,
            feature_vars: HashMap::new(),
            template_options: None,
            resolve_devcontainer_id: true,
            resolve_workspace_folder_vars: true,
        })
    }

    /// Create a substitution context for a pass that has **no workspace folder**.
    ///
    /// `set-up` adopts an already-running container and takes no `--workspace-folder`,
    /// so there is no host workspace for `${localWorkspaceFolder}`,
    /// `${localWorkspaceFolderBasename}` or `${devcontainerId}` to name. The reference
    /// CLI leaves all three literal on that surface; deacon used to anchor at the
    /// process cwd and substitute an invented answer into both the reported
    /// configuration and the lifecycle commands it exec'd (#510).
    ///
    /// `anchor` is a MECHANICAL anchor only — it roots lifecycle phase markers and the
    /// host-side working directory, and no variable may observe it. The absence of a
    /// workspace is carried explicitly by `resolve_workspace_folder_vars: false` and
    /// `resolve_devcontainer_id: false` rather than by a dummy path that reads like a
    /// real workspace.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::variable::SubstitutionContext;
    /// use std::path::Path;
    ///
    /// # fn example() -> anyhow::Result<()> {
    /// let context = SubstitutionContext::without_workspace(Path::new("."))?;
    /// assert!(!context.resolve_workspace_folder_vars);
    /// assert!(!context.resolve_devcontainer_id);
    /// # Ok(())
    /// # }
    /// ```
    pub fn without_workspace(anchor: &Path) -> Result<Self> {
        Ok(Self {
            resolve_devcontainer_id: false,
            resolve_workspace_folder_vars: false,
            ..Self::new(anchor)?
        })
    }

    /// The `${devcontainerId}` a context starts with when nobody has told it the
    /// container's id-labels: the spec computation over the workspace label alone.
    ///
    /// **This used to be a different algorithm entirely** — a `DefaultHasher` of
    /// the workspace path string, truncated to 12 hex characters — and because
    /// the config loader resolves the token at load time, it was the value users
    /// actually saw, while [`crate::container::compute_dev_container_id`] reached
    /// only Feature-declared mounts. Two implementations of one token, disagreeing
    /// ([#670]). `DefaultHasher` also carries no stability guarantee across Rust
    /// releases, so that value could change under a rebuild of deacon itself,
    /// which is the one thing the spec REQUIRES of this id.
    ///
    /// Callers that know the real id-labels replace this via
    /// [`Self::set_devcontainer_id_from_labels`] — the loader does it for every
    /// `up`/`exec`/`build` invocation, from `{local_folder, config_file}` or the
    /// caller's `--id-label` pairs. What is left here is the fallback for a
    /// context built with nothing but a workspace path, and it is at least the
    /// same algorithm over a smaller label set rather than a second one.
    ///
    /// [#670]: https://github.com/get2knowio/deacon/issues/670
    fn generate_devcontainer_id(workspace_path: &str) -> String {
        crate::container::compute_dev_container_id(&[(
            crate::container::LABEL_LOCAL_FOLDER.to_string(),
            workspace_path.to_string(),
        )])
    }

    /// Set `${devcontainerId}` from the container's id-labels, which is the only
    /// input the spec's computation takes (`devcontainer-id-variable.md:44-68`).
    ///
    /// Mirrors the reference's `beforeContainerSubstitute` pass: the id is known
    /// once the id-labels are, which is before the container exists but after the
    /// workspace and config file are resolved.
    pub fn set_devcontainer_id_from_labels(&mut self, id_labels: &[(String, String)]) {
        self.devcontainer_id = crate::container::compute_dev_container_id(id_labels);
    }

    /// Set container workspace folder path for in-container variable substitution
    pub fn with_container_workspace_folder(mut self, container_workspace_folder: String) -> Self {
        self.container_workspace_folder = Some(container_workspace_folder);
        self
    }

    /// Set container environment variables for in-container variable substitution
    pub fn with_container_env(mut self, container_env: HashMap<String, String>) -> Self {
        self.container_env = Some(container_env);
        self
    }

    /// Set feature-provided variables for advanced substitution
    pub fn with_feature_vars(mut self, feature_vars: HashMap<String, String>) -> Self {
        self.feature_vars = feature_vars;
        self
    }

    /// Add a single feature variable
    pub fn add_feature_var(&mut self, key: String, value: String) {
        self.feature_vars.insert(key, value);
    }

    /// Seed `${containerWorkspaceFolder}` from the config's authored
    /// `workspaceFolder`, RESOLVING it first if it is itself a template.
    ///
    /// This is the reference CLI's own prologue: `substitute()` resolves
    /// `context.containerWorkspaceFolder` against the context being built before
    /// it substitutes the document, so an authored
    /// `"workspaceFolder": "/baz/${localWorkspaceFolderBasename}"` makes every
    /// later `${containerWorkspaceFolder}` expand to `/baz/red` rather than
    /// surviving as a literal (`spec-common/variableSubstitution.ts:30-32`, with
    /// a test at `src/test/variableSubstitution.test.ts:60`).
    ///
    /// Both callers previously refused to seed a value containing `${`, which
    /// left the token literal everywhere for exactly the common idiom
    /// `"workspaceFolder": "/workspaces/${localWorkspaceFolderBasename}"` (#669).
    ///
    /// An empty or whitespace-only value is still ignored: it is not a folder,
    /// and answering the token with `""` would be worse than deferring it.
    /// Resolution is single-pass and deliberately non-recursive, so a
    /// self-referential `${containerWorkspaceFolder}` inside `workspaceFolder`
    /// stays literal instead of looping.
    pub fn seed_container_workspace_folder(&mut self, authored: &str) {
        if authored.trim().is_empty() {
            return;
        }
        let mut report = SubstitutionReport::default();
        let resolved = VariableSubstitution::substitute_string(authored, self, &mut report);
        if !resolved.trim().is_empty() {
            self.container_workspace_folder = Some(resolved);
        }
    }
}

/// Report of variable substitutions performed
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SubstitutionReport {
    /// Map of variable names to their resolved values
    pub replacements: HashMap<String, String>,
    /// List of unknown variables that were left unchanged
    pub unknown_variables: Vec<String>,
    /// Variables that failed to resolve in strict mode
    pub failed_variables: Vec<String>,
    /// Cycle detection warnings
    pub cycle_warnings: Vec<String>,
    /// Number of substitution passes performed
    pub passes: usize,
    /// Environment lookups that name NO variable — `${localEnv}`, `${env}`, and
    /// `${containerEnv}` once a container environment is available — as the
    /// token's inner text (`localEnv`). The token is left literal in the output;
    /// the caller turns the first entry into an error with
    /// [`SubstitutionReport::ensure_variable_names_given`], because the reference
    /// CLI fails the whole operation on one (`lookupValue` throws when a lookup
    /// carries no arguments, `spec-common/variableSubstitution.ts`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_variable_names: Vec<String>,
}

impl SubstitutionReport {
    /// Create a new empty substitution report
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a successful variable replacement
    pub fn add_replacement(&mut self, variable: String, value: String) {
        self.replacements.insert(variable, value);
    }

    /// Record an unknown variable that was left unchanged
    pub fn add_unknown_variable(&mut self, variable: String) {
        self.unknown_variables.push(variable);
    }

    /// Record a variable that failed to resolve in strict mode
    pub fn add_failed_variable(&mut self, variable: String) {
        self.failed_variables.push(variable);
    }

    /// Record a cycle detection warning
    pub fn add_cycle_warning(&mut self, warning: String) {
        self.cycle_warnings.push(warning);
    }

    /// Record an environment lookup that names no variable (`${localEnv}`).
    pub fn add_missing_variable_name(&mut self, variable_expr: String) {
        self.missing_variable_names.push(variable_expr);
    }

    /// Fail when any lookup in this pass named no variable.
    ///
    /// The reference CLI throws on the first `${localEnv}` / `${env}` /
    /// `${containerEnv}` that carries no variable name, and that fails the whole
    /// operation: `up`, `build` and `run-user-commands` exit 1 with the message
    /// in their result document, `read-configuration` exits 1 with an empty
    /// stdout. The message is the reference's own sentence, naming the token and
    /// — when the caller knows it — the configuration file's base name.
    ///
    /// `${localEnv:}`, with an EMPTY name, is a different token: it resolves to
    /// the empty string on both CLIs and is never recorded here.
    pub fn ensure_variable_names_given(&self, config_file: Option<&Path>) -> Result<()> {
        match self.missing_variable_names.first() {
            None => Ok(()),
            Some(expr) => Err(DeaconError::Config(ConfigError::VariableNameMissing {
                token: format!("${{{}}}", expr),
                file: config_file
                    .and_then(|p| p.file_name())
                    .map(|name| name.to_string_lossy().into_owned()),
            })),
        }
    }

    /// Increment the pass counter
    pub fn increment_passes(&mut self) {
        self.passes += 1;
    }

    /// Check if any substitutions were performed
    pub fn has_substitutions(&self) -> bool {
        !self.replacements.is_empty() || !self.unknown_variables.is_empty()
    }

    /// Check if there were any errors in strict mode
    pub fn has_errors(&self) -> bool {
        !self.failed_variables.is_empty()
    }

    /// Check if there were any cycle warnings
    pub fn has_cycles(&self) -> bool {
        !self.cycle_warnings.is_empty()
    }
}

/// Variable substitution engine
pub struct VariableSubstitution;

impl VariableSubstitution {
    /// Apply variable substitution to a string value with advanced options
    ///
    /// This method supports:
    /// 1. Multi-pass nested variable resolution
    /// 2. Cycle detection and prevention
    /// 3. Strict mode for failing on unresolved variables
    ///
    /// ## Arguments
    ///
    /// * `input` - Input string that may contain variable tokens
    /// * `context` - Substitution context with variable values
    /// * `options` - Options controlling substitution behavior
    /// * `report` - Mutable report to track substitutions
    ///
    /// ## Returns
    ///
    /// Returns the input string with variable tokens replaced by their resolved values.
    #[instrument(skip_all, fields(input_length = input.len(), max_depth = options.max_depth, strict = options.strict))]
    pub fn substitute_string_advanced(
        input: &str,
        context: &SubstitutionContext,
        options: &SubstitutionOptions,
        report: &mut SubstitutionReport,
    ) -> Result<String> {
        if !options.enable_nested {
            // Single-pass mode for backward compatibility
            report.increment_passes();
            return Ok(Self::substitute_string_single_pass(input, context, report));
        }

        let mut result = input.to_string();
        let mut depth = 0;
        let mut previous_results = std::collections::HashSet::new();

        while depth < options.max_depth {
            let new_result = Self::substitute_string_single_pass(&result, context, report);
            report.increment_passes();

            // Check for cycle detection
            if previous_results.contains(&new_result) {
                let cycle_warning = format!(
                    "Cycle detected in variable substitution at depth {}: '{}'",
                    depth, new_result
                );
                debug!("{}", cycle_warning);
                report.add_cycle_warning(cycle_warning);
                break;
            }

            // If no changes were made, we're done
            if new_result == result {
                break;
            }

            previous_results.insert(result.clone());
            result = new_result;
            depth += 1;
        }

        // Check if we hit max depth without resolution
        if depth >= options.max_depth {
            let warning = format!(
                "Variable substitution reached maximum depth {} without full resolution: '{}'",
                options.max_depth, result
            );
            debug!("{}", warning);
            report.add_cycle_warning(warning);
        }

        // In strict mode, fail if there are unresolved variables
        if options.strict && Self::has_unresolved_variables(&result) {
            let unresolved = Self::extract_unresolved_variables(&result);
            for var in &unresolved {
                report.add_failed_variable(var.clone());
            }
            return Err(DeaconError::Config(ConfigError::Validation {
                message: format!(
                    "Unresolved variables in strict mode: {}",
                    unresolved.join(", ")
                ),
            }));
        }

        Ok(result)
    }

    /// Apply variable substitution to a string value (backward compatible)
    ///
    /// This method:
    /// 1. Finds all variable tokens using regex pattern matching
    /// 2. Resolves each variable from the substitution context
    /// 3. Replaces tokens with resolved values
    /// 4. Records replacements in the substitution report
    /// 5. Leaves unknown variables unchanged
    ///
    /// ## Arguments
    ///
    /// * `input` - Input string that may contain variable tokens
    /// * `context` - Substitution context with variable values
    /// * `report` - Mutable report to track substitutions
    ///
    /// ## Returns
    ///
    /// Returns the input string with variable tokens replaced by their resolved values.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::variable::{VariableSubstitution, SubstitutionContext, SubstitutionReport};
    /// use std::path::Path;
    ///
    /// # fn example() -> anyhow::Result<()> {
    /// let context = SubstitutionContext::new(Path::new("/workspace"))?;
    /// let mut report = SubstitutionReport::new();
    ///
    /// let result = VariableSubstitution::substitute_string(
    ///     "${localWorkspaceFolder}/src",
    ///     &context,
    ///     &mut report
    /// );
    ///
    /// println!("Result: {}", result);
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(input_length = input.len()))]
    pub fn substitute_string(
        input: &str,
        context: &SubstitutionContext,
        report: &mut SubstitutionReport,
    ) -> String {
        Self::substitute_string_single_pass(input, context, report)
    }

    /// Single-pass variable substitution implementation
    fn substitute_string_single_pass(
        input: &str,
        context: &SubstitutionContext,
        report: &mut SubstitutionReport,
    ) -> String {
        let result = VARIABLE_REGEX.replace_all(input, |caps: &regex::Captures| {
            let variable_expr = &caps[1];

            debug!("Processing variable: {}", variable_expr);

            // A lookup with NO variable name. The reference splits the token on
            // `:` and throws when nothing follows the lookup kind; `${localEnv:}`
            // has one (empty) argument and is not this case. `${containerEnv}` is
            // only looked up once a container environment exists — before that
            // the reference leaves it alone, as every `${containerEnv:*}` is.
            let names_no_variable = match variable_expr {
                "localEnv" | "env" => true,
                "containerEnv" => context.container_env.is_some(),
                _ => false,
            };
            if names_no_variable {
                debug!("Lookup '{}' names no variable", variable_expr);
                report.add_missing_variable_name(variable_expr.to_string());
                return format!("${{{}}}", variable_expr);
            }

            match Self::resolve_variable(variable_expr, context) {
                Some(value) => {
                    // The NAME only: a `${localEnv:…}` value is a host variable
                    // and may be a credential nobody registered for redaction (#999).
                    debug!(
                        value_len = value.len(),
                        "Resolved variable '{}'", variable_expr
                    );
                    report.add_replacement(variable_expr.to_string(), value.clone());
                    value
                }
                None => {
                    debug!("Unknown variable '{}' - leaving unchanged", variable_expr);
                    report.add_unknown_variable(variable_expr.to_string());
                    format!("${{{}}}", variable_expr)
                }
            }
        });

        result.to_string()
    }

    /// Check if a string contains unresolved variable tokens
    fn has_unresolved_variables(input: &str) -> bool {
        VARIABLE_REGEX.is_match(input)
    }

    /// Extract unresolved variable names from a string
    fn extract_unresolved_variables(input: &str) -> Vec<String> {
        VARIABLE_REGEX
            .captures_iter(input)
            .map(|caps| caps[1].to_string())
            .collect()
    }

    /// Resolve a variable expression to its value
    ///
    /// Handles the supported variable types:
    /// - `localWorkspaceFolder` - Returns canonical workspace path
    /// - `localEnv:VAR` - Returns environment variable or empty string if missing
    /// - `devcontainerId` - Returns deterministic container ID
    /// - `containerWorkspaceFolder` - Returns container workspace path (if available)
    /// - `containerEnv:VAR` - Returns container environment variable (if available)
    /// - `feature:VAR` - Returns feature-provided variable (if available)
    fn resolve_variable(variable_expr: &str, context: &SubstitutionContext) -> Option<String> {
        match variable_expr {
            // Both workspace-derived tokens are gated together: a pass with no workspace
            // (`set-up`, via `without_workspace`) has no answer for either, and the
            // reference CLI leaves both literal there. `None` preserves the token, the
            // same deferral `containerWorkspaceFolder` and `devcontainerId` use below.
            "localWorkspaceFolder" if context.resolve_workspace_folder_vars => {
                Some(context.local_workspace_folder.clone())
            }
            "localWorkspaceFolderBasename" if context.resolve_workspace_folder_vars => Some(
                std::path::Path::new(&context.local_workspace_folder)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            "localWorkspaceFolder" | "localWorkspaceFolderBasename" => None,
            // Per the reference CLI, `${devcontainerId}` is only resolved once a
            // container identity exists. When `resolve_devcontainer_id` is false
            // (config-load / `read-configuration` output before any container),
            // return None so the literal token is preserved for a later
            // container-aware pass — mirroring the `containerEnv` deferral above.
            "devcontainerId" if context.resolve_devcontainer_id => {
                Some(context.devcontainer_id.clone())
            }
            "devcontainerId" => None,
            "containerWorkspaceFolder" => context.container_workspace_folder.clone(),
            "containerWorkspaceFolderBasename" => {
                context.container_workspace_folder.as_ref().map(|p| {
                    std::path::Path::new(p)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
            }
            // Per containers.dev spec, `${env:VAR}` is an alias for
            // `${localEnv:VAR}` (https://containers.dev/implementors/json_reference/).
            expr if expr.starts_with("env:") => {
                Some(resolve_env_with_default(&expr[4..], &context.local_env))
            }
            expr if expr.starts_with("localEnv:") => {
                Some(resolve_env_with_default(&expr[9..], &context.local_env))
            }
            expr if expr.starts_with("containerEnv:") => {
                let body = &expr[13..]; // Remove "containerEnv:" prefix
                let (env_var, default) = split_env_default(body);
                // Three-pass model per upstream (variableSubstitution.ts: `replaceWithContext`
                // has NO case for containerEnv in pass 1; tokens fall through to the
                // `default: return match` branch). When `container_env` is None we are in
                // pass 1 (config load, pre-probe): leave the token literal so a later
                // `containerSubstitute` pass can resolve it. Only when `container_env` is
                // Some — pass 3, after the container env probe — do we resolve.
                context.container_env.as_ref().map(|env| {
                    env.get(env_var)
                        .cloned()
                        .unwrap_or_else(|| default.map(String::from).unwrap_or_default())
                })
            }
            expr if expr.starts_with("feature:") => {
                let feature_var = &expr[8..]; // Remove "feature:" prefix
                context.feature_vars.get(feature_var).cloned()
            }
            expr if expr.starts_with("templateOption:") => {
                let option_name = &expr[15..]; // Remove "templateOption:" prefix
                context
                    .template_options
                    .as_ref()
                    .and_then(|options| options.get(option_name).cloned())
            }
            _ => None, // Unknown variable
        }
    }
}

/// Split an env-variable lookup body of the form `VAR` or `VAR:default` into
/// the variable name and an optional fallback.
///
/// Colons are separators all the way down, and anything past the default is
/// DISCARDED — `${localEnv:VAR:default:a:b:c}` falls back to `default`, not to
/// `default:a:b:c`. That is the reference CLI's rule: it splits the whole token
/// on `:`, treats `parts[0]` as the variable and `parts[1..]` as arguments, and
/// `lookupValue` reads only `args[0]` (the name) and `args[1]` (the default)
/// (`spec-common/variableSubstitution.ts:85-89` and `:137-155`, with an explicit
/// test at `src/test/variableSubstitution.test.ts:122`). The spec documents no
/// `:default` suffix at all, so on this surface the reference is the authority
/// (#668).
///
/// Both `${localEnv:VAR:fallback}` and `${env:VAR:fallback}` resolve via this
/// rule, as does `${containerEnv:VAR:fallback}`.
fn split_env_default(body: &str) -> (&str, Option<&str>) {
    let mut parts = body.split(':');
    let name = parts.next().unwrap_or("");
    (name, parts.next())
}

/// Resolve `${localEnv:VAR}` / `${env:VAR}` (with optional default) against
/// a host-env map. Missing without default yields empty string; missing with
/// default yields the default string.
fn resolve_env_with_default(body: &str, env: &std::collections::HashMap<String, String>) -> String {
    let (name, default) = split_env_default(body);
    env.get(name)
        .cloned()
        .unwrap_or_else(|| default.map(String::from).unwrap_or_default())
}

impl VariableSubstitution {
    /// Apply substitution to a JSON value recursively
    ///
    /// This method handles substitution in JSON values that may contain strings,
    /// arrays of strings, or objects with string values. It recursively processes
    /// the JSON structure to find and substitute variable tokens.
    ///
    /// ## Arguments
    ///
    /// * `value` - JSON value to process
    /// * `context` - Substitution context with variable values
    /// * `report` - Mutable report to track substitutions
    ///
    /// ## Returns
    ///
    /// Returns the JSON value with variable substitutions applied to string values.
    pub fn substitute_json_value(
        value: &Value,
        context: &SubstitutionContext,
        report: &mut SubstitutionReport,
    ) -> Value {
        Self::substitute_json_value_with_options(
            value,
            context,
            &SubstitutionOptions::default(),
            report,
        )
        .unwrap_or_else(|err| {
            // Log warning when advanced substitution fails in strict mode
            tracing::warn!(
                "Advanced substitution failed, falling back to original value: {}",
                err
            );
            value.clone()
        })
    }

    /// Apply substitution to a JSON value recursively with advanced options
    ///
    /// This method supports advanced substitution features including:
    /// - Multi-pass nested variable resolution
    /// - Strict mode error handling
    /// - Cycle detection
    ///
    /// ## Arguments
    ///
    /// * `value` - JSON value to process
    /// * `context` - Substitution context with variable values
    /// * `options` - Options controlling substitution behavior
    /// * `report` - Mutable report to track substitutions
    ///
    /// ## Returns
    ///
    /// Returns the JSON value with variable substitutions applied to string values.
    pub fn substitute_json_value_with_options(
        value: &Value,
        context: &SubstitutionContext,
        options: &SubstitutionOptions,
        report: &mut SubstitutionReport,
    ) -> Result<Value> {
        match value {
            Value::String(s) => {
                let substituted = Self::substitute_string_advanced(s, context, options, report)?;
                Ok(Value::String(substituted))
            }
            Value::Array(arr) => {
                let mut substituted = Vec::new();
                for v in arr {
                    substituted.push(Self::substitute_json_value_with_options(
                        v, context, options, report,
                    )?);
                }
                Ok(Value::Array(substituted))
            }
            Value::Object(obj) => {
                let mut substituted = serde_json::Map::new();
                for (k, v) in obj {
                    substituted.insert(
                        k.clone(),
                        Self::substitute_json_value_with_options(v, context, options, report)?,
                    );
                }
                Ok(Value::Object(substituted))
            }
            // For non-string values, return as-is
            _ => Ok(value.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// #999: `{:?}` of a context names the variables of every map but never prints a
    /// value — `local_env` is the developer's whole host environment.
    #[test]
    fn debug_names_variables_but_never_prints_their_values() -> anyhow::Result<()> {
        const NAME: &str = "DEACON_TEST_SECRET";
        const VALUE: &str = "s3cr3t-sentinel";
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?
            .with_container_env(HashMap::from([(
                "CONTAINER_TOKEN".to_string(),
                format!("container-{VALUE}"),
            )]))
            .with_feature_vars(HashMap::from([(
                "FEATURE_OPT".to_string(),
                format!("feature-{VALUE}"),
            )]));
        context
            .local_env
            .insert(NAME.to_string(), VALUE.to_string());
        context.template_options = Some(HashMap::from([(
            "TEMPLATE_OPT".to_string(),
            format!("template-{VALUE}"),
        )]));

        for rendered in [format!("{context:?}"), format!("{context:#?}")] {
            assert!(!rendered.contains(VALUE), "a value leaked: {rendered}");
            for name in [NAME, "CONTAINER_TOKEN", "FEATURE_OPT", "TEMPLATE_OPT"] {
                assert!(rendered.contains(name), "{name} missing: {rendered}");
            }
            // `Debug` escapes strings, so a Windows path's `\` renders as `\\`:
            // look for the escaped spelling, which is what the output holds.
            let escaped = |s: &str| format!("{s:?}").trim_matches('"').to_string();
            assert!(rendered.contains(&escaped(&context.local_workspace_folder)));
            assert!(rendered.contains(&escaped(&context.devcontainer_id)));
        }
        Ok(())
    }

    #[test]
    fn test_substitution_context_creation() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;

        // Should have canonical path
        assert!(
            context
                .local_workspace_folder
                .contains(temp_dir.path().file_name().unwrap().to_str().unwrap())
        );

        // Should have environment variables
        assert!(!context.local_env.is_empty());

        // Should have deterministic devcontainer ID, in the spec's shape (#670)
        assert_eq!(context.devcontainer_id.len(), 52);

        // ID should be deterministic
        let context2 = SubstitutionContext::new(temp_dir.path())?;
        assert_eq!(context.devcontainer_id, context2.devcontainer_id);

        Ok(())
    }

    #[test]
    fn test_basic_variable_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        // Test localWorkspaceFolder substitution
        let input = "${localWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert!(result.starts_with(&context.local_workspace_folder));
        assert!(result.ends_with("/src"));
        assert!(report.replacements.contains_key("localWorkspaceFolder"));

        Ok(())
    }

    #[test]
    fn test_devcontainer_id_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "container-${devcontainerId}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert!(result.starts_with("container-"));
        // 52 base-32 digits, per `devcontainer-id-variable.md:44-68` (#670).
        assert_eq!(result.len(), "container-".len() + 52);
        assert!(report.replacements.contains_key("devcontainerId"));

        Ok(())
    }

    #[test]
    fn test_without_workspace_leaves_workspace_vars_literal() -> anyhow::Result<()> {
        // Parity (#510): `set-up` takes no `--workspace-folder`, so the three
        // workspace-derived variables have no answer and the reference CLI leaves
        // all three literal. `${localEnv:*}` still resolves — that is the whole
        // point of gating the workspace variables rather than the pass.
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::without_workspace(temp_dir.path())?;
        context.local_env.insert(
            "DEACON_TEST_SETUP_SCOPE".to_string(),
            "resolved".to_string(),
        );
        let mut report = SubstitutionReport::new();

        let input = "ws=${localWorkspaceFolder} base=${localWorkspaceFolderBasename} \
                     id=${devcontainerId} env=${localEnv:DEACON_TEST_SETUP_SCOPE}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(
            result,
            "ws=${localWorkspaceFolder} base=${localWorkspaceFolderBasename} \
             id=${devcontainerId} env=resolved",
            "workspace-derived variables must survive as literals while localEnv resolves"
        );
        for var in [
            "localWorkspaceFolder",
            "localWorkspaceFolderBasename",
            "devcontainerId",
        ] {
            assert!(
                !report.replacements.contains_key(var),
                "{var} must not be recorded as replaced"
            );
        }

        // The anchor is mechanical: it still populates the field the lifecycle
        // helper uses to root phase markers, it is just not observable as a variable.
        assert!(!context.local_workspace_folder.is_empty());

        Ok(())
    }

    #[test]
    fn test_devcontainer_id_left_literal_when_disabled() -> anyhow::Result<()> {
        // Parity (#219): before a container identity exists,
        // `${devcontainerId}` must survive substitution as a literal while
        // other variables still resolve.
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        context.resolve_devcontainer_id = false;
        let mut report = SubstitutionReport::new();

        let input = "vol-${devcontainerId}-${localWorkspaceFolderBasename}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert!(
            result.starts_with("vol-${devcontainerId}-"),
            "devcontainerId should remain literal, got: {result}"
        );
        assert!(
            !report.replacements.contains_key("devcontainerId"),
            "devcontainerId must not be recorded as replaced"
        );
        assert!(
            report
                .replacements
                .contains_key("localWorkspaceFolderBasename"),
            "other variables must still resolve"
        );

        Ok(())
    }

    #[test]
    fn test_local_env_substitution() -> anyhow::Result<()> {
        // Use a unique env var to avoid interference with other tests running in parallel.
        const VAR: &str = "DEACON_TEST_LOCAL_ENV_SUBST";
        temp_env::with_var(VAR, Some("test_value"), || -> anyhow::Result<()> {
            let temp_dir = TempDir::new()?;
            let context = SubstitutionContext::new(temp_dir.path())?;
            let mut report = SubstitutionReport::new();

            let input = &format!("Value: ${{localEnv:{VAR}}}");
            let result = VariableSubstitution::substitute_string(input, &context, &mut report);

            assert_eq!(result, "Value: test_value");
            assert!(report.replacements.contains_key(&format!("localEnv:{VAR}")));
            Ok(())
        })
    }

    #[test]
    fn test_local_workspace_folder_basename() -> anyhow::Result<()> {
        // Per containers.dev json_reference, ${localWorkspaceFolderBasename}
        // is the last path component of the workspace folder.
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let result = VariableSubstitution::substitute_string(
            "name-${localWorkspaceFolderBasename}",
            &context,
            &mut report,
        );

        let expected_basename = temp_dir
            .path()
            .canonicalize()?
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(result, format!("name-{expected_basename}"));
        Ok(())
    }

    #[test]
    fn test_env_alias_for_local_env() -> anyhow::Result<()> {
        // `${env:VAR}` is the upstream-aligned alias for `${localEnv:VAR}`.
        const VAR: &str = "DEACON_TEST_ENV_ALIAS";
        temp_env::with_var(VAR, Some("from-env-alias"), || -> anyhow::Result<()> {
            let temp_dir = TempDir::new()?;
            let context = SubstitutionContext::new(temp_dir.path())?;
            let mut report = SubstitutionReport::new();

            let result = VariableSubstitution::substitute_string(
                &format!("${{env:{VAR}}}"),
                &context,
                &mut report,
            );

            assert_eq!(result, "from-env-alias");
            Ok(())
        })
    }

    #[test]
    fn test_local_env_with_default() -> anyhow::Result<()> {
        // Per containers.dev, `${localEnv:VAR:default}` falls back to the
        // default literal when VAR is unset. A set VAR ignores the default.
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        // Ensure clean slate: remove the keys from local_env, since
        // SubstitutionContext::new captures the real env at construction.
        context.local_env.remove("DEACON_TEST_DEFAULT_UNSET");
        context.local_env.insert(
            "DEACON_TEST_DEFAULT_SET".to_string(),
            "real-value".to_string(),
        );
        let mut report = SubstitutionReport::new();

        let unset = VariableSubstitution::substitute_string(
            "${localEnv:DEACON_TEST_DEFAULT_UNSET:fallback-value}",
            &context,
            &mut report,
        );
        assert_eq!(unset, "fallback-value");

        let set = VariableSubstitution::substitute_string(
            "${localEnv:DEACON_TEST_DEFAULT_SET:fallback-value}",
            &context,
            &mut report,
        );
        assert_eq!(set, "real-value");
        Ok(())
    }

    /// Colons are separators all the way down: everything past the default is
    /// discarded, on all three env families ([#668]). The reference's own test
    /// for this asserts `${localEnv:baz:default:a:b:c}` → `default`
    /// (`src/test/variableSubstitution.test.ts:122`).
    ///
    /// [#668]: https://github.com/get2knowio/deacon/issues/668
    #[test]
    fn a_default_stops_at_the_next_colon() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        context.local_env.remove("DEACON_TEST_MULTI_COLON");
        context.container_env = Some(HashMap::new());
        let mut report = SubstitutionReport::new();

        for token in [
            "${localEnv:DEACON_TEST_MULTI_COLON:default:a:b:c}",
            "${env:DEACON_TEST_MULTI_COLON:default:a:b:c}",
            "${containerEnv:DEACON_TEST_MULTI_COLON:default:a:b:c}",
        ] {
            assert_eq!(
                VariableSubstitution::substitute_string(token, &context, &mut report),
                "default",
                "{token} must fall back to the first default segment alone"
            );
        }

        // The neighbours that already agreed, kept as control arms so a fix that
        // simply dropped everything after the first colon would not pass.
        assert_eq!(
            VariableSubstitution::substitute_string(
                "${localEnv:DEACON_TEST_MULTI_COLON:default}",
                &context,
                &mut report
            ),
            "default"
        );
        assert_eq!(
            VariableSubstitution::substitute_string(
                "${localEnv:DEACON_TEST_MULTI_COLON:}",
                &context,
                &mut report
            ),
            "",
            "an empty default segment is still a default"
        );
        Ok(())
    }

    /// An authored `workspaceFolder` that is itself a template is resolved
    /// before it seeds `${containerWorkspaceFolder}` ([#669]) — the reference's
    /// `substitute()` prologue (`spec-common/variableSubstitution.ts:30-32`).
    ///
    /// [#669]: https://github.com/get2knowio/deacon/issues/669
    #[test]
    fn a_templated_workspace_folder_is_resolved_before_it_seeds_the_context() -> anyhow::Result<()>
    {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("red");
        std::fs::create_dir_all(&workspace)?;
        let mut context = SubstitutionContext::new(&workspace)?;
        context.seed_container_workspace_folder("/baz/${localWorkspaceFolderBasename}");
        assert_eq!(
            context.container_workspace_folder.as_deref(),
            Some("/baz/red")
        );

        let mut report = SubstitutionReport::new();
        assert_eq!(
            VariableSubstitution::substitute_string(
                "${containerWorkspaceFolder}|${containerWorkspaceFolderBasename}",
                &context,
                &mut report
            ),
            "/baz/red|red"
        );
        Ok(())
    }

    /// The seeding rule's edges: a literal value is seeded verbatim, and a value
    /// that is empty — authored empty, or resolving to empty — is NOT seeded, so
    /// the token defers to a later container-aware pass rather than being
    /// answered with nothing.
    #[test]
    fn seeding_ignores_a_value_that_is_not_a_folder() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        context.local_env.remove("DEACON_TEST_NO_SUCH_FOLDER");

        context.seed_container_workspace_folder("/plain/folder");
        assert_eq!(
            context.container_workspace_folder.as_deref(),
            Some("/plain/folder")
        );

        context.container_workspace_folder = None;
        for authored in ["", "   ", "${localEnv:DEACON_TEST_NO_SUCH_FOLDER}"] {
            context.seed_container_workspace_folder(authored);
            assert_eq!(
                context.container_workspace_folder, None,
                "{authored:?} is not a folder and must not answer the token"
            );
        }
        Ok(())
    }

    #[test]
    fn test_missing_env_var_becomes_empty() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "Value: ${localEnv:NONEXISTENT_VAR}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Value: ");
        assert!(report.replacements.contains_key("localEnv:NONEXISTENT_VAR"));

        Ok(())
    }

    #[test]
    fn test_unknown_variable_left_unchanged() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "Value: ${unknownVariable}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Value: ${unknownVariable}");
        assert!(
            report
                .unknown_variables
                .contains(&"unknownVariable".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_multiple_variables_in_string() -> anyhow::Result<()> {
        temp_env::with_var("TEST_VAR", Some("test"), || -> anyhow::Result<()> {
            let temp_dir = TempDir::new()?;
            let context = SubstitutionContext::new(temp_dir.path())?;
            let mut report = SubstitutionReport::new();

            let input = "${localWorkspaceFolder}/src/${localEnv:TEST_VAR}/${devcontainerId}";
            let result = VariableSubstitution::substitute_string(input, &context, &mut report);

            assert!(result.contains(&context.local_workspace_folder));
            assert!(result.contains("test"));
            assert!(result.contains(&context.devcontainer_id));
            assert_eq!(report.replacements.len(), 3);
            Ok(())
        })
    }

    #[test]
    fn test_json_value_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        // Test string substitution
        let string_value = Value::String("${localWorkspaceFolder}/src".to_string());
        let result =
            VariableSubstitution::substitute_json_value(&string_value, &context, &mut report);

        if let Value::String(s) = result {
            assert!(s.starts_with(&context.local_workspace_folder));
            assert!(s.ends_with("/src"));
        } else {
            panic!("Expected string value");
        }

        // Test array substitution
        let array_value = Value::Array(vec![
            Value::String("${localWorkspaceFolder}/src".to_string()),
            Value::String("${devcontainerId}".to_string()),
        ]);
        let result =
            VariableSubstitution::substitute_json_value(&array_value, &context, &mut report);

        if let Value::Array(arr) = result {
            assert_eq!(arr.len(), 2);
            if let Value::String(s) = &arr[0] {
                assert!(s.starts_with(&context.local_workspace_folder));
            }
            if let Value::String(s) = &arr[1] {
                assert_eq!(s, &context.devcontainer_id);
            }
        } else {
            panic!("Expected array value");
        }

        Ok(())
    }

    #[test]
    fn test_nested_braces_ignored() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        // Nested braces should not be processed correctly
        let input = "${localWorkspaceFolder${invalid}}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        // Should be left unchanged because the regex will match "${localWorkspaceFolder${invalid" which is unknown
        assert_eq!(result, input);
        assert!(
            report
                .unknown_variables
                .contains(&"localWorkspaceFolder${invalid".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_substitution_report() {
        let mut report = SubstitutionReport::new();

        assert!(!report.has_substitutions());

        report.add_replacement("var1".to_string(), "value1".to_string());
        report.add_unknown_variable("var2".to_string());

        assert!(report.has_substitutions());
        assert_eq!(report.replacements.len(), 1);
        assert_eq!(report.unknown_variables.len(), 1);
        assert_eq!(report.replacements.get("var1"), Some(&"value1".to_string()));
        assert!(report.unknown_variables.contains(&"var2".to_string()));
    }

    #[test]
    fn test_deterministic_devcontainer_id() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let path = temp_dir.path();

        // Create multiple contexts with the same path
        let context1 = SubstitutionContext::new(path)?;
        let context2 = SubstitutionContext::new(path)?;

        // IDs should be identical for the same path
        assert_eq!(context1.devcontainer_id, context2.devcontainer_id);

        // ID should be 52 base-32 digits (#670)
        assert_eq!(context1.devcontainer_id.len(), 52);

        // ID should be in the base-32 alphabet `0-9a-v`, NOT hexadecimal
        assert!(
            context1
                .devcontainer_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b))
        );

        Ok(())
    }

    #[test]
    fn test_container_workspace_folder_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?
            .with_container_workspace_folder("/workspaces/test".to_string());
        let mut report = SubstitutionReport::new();

        let input = "${containerWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "/workspaces/test/src");
        assert!(report.replacements.contains_key("containerWorkspaceFolder"));

        Ok(())
    }

    #[test]
    fn test_container_workspace_folder_not_available() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "${containerWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        // Should be left unchanged when container workspace folder is not available
        assert_eq!(result, "${containerWorkspaceFolder}/src");
        assert!(
            report
                .unknown_variables
                .contains(&"containerWorkspaceFolder".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_container_env_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut container_env = HashMap::new();
        container_env.insert("NODE_ENV".to_string(), "production".to_string());

        let context = SubstitutionContext::new(temp_dir.path())?.with_container_env(container_env);
        let mut report = SubstitutionReport::new();

        let input = "Environment: ${containerEnv:NODE_ENV}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Environment: production");
        assert!(report.replacements.contains_key("containerEnv:NODE_ENV"));

        Ok(())
    }

    #[test]
    fn test_container_env_missing_var() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let container_env = HashMap::new();

        let context = SubstitutionContext::new(temp_dir.path())?.with_container_env(container_env);
        let mut report = SubstitutionReport::new();

        let input = "Environment: ${containerEnv:MISSING_VAR}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Environment: ");
        assert!(report.replacements.contains_key("containerEnv:MISSING_VAR"));

        Ok(())
    }

    /// #916: a lookup that names NO variable is recorded and reported as the
    /// reference's error; `${localEnv:}` (an EMPTY name) is not, and neither is a
    /// bare `${containerEnv}` before there is a container to look it up in.
    #[test]
    fn a_lookup_naming_no_variable_fails_as_in_the_reference() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;

        for token in ["${localEnv}", "${env}"] {
            let mut report = SubstitutionReport::new();
            let out = VariableSubstitution::substitute_string(
                &format!("[{token}]"),
                &context,
                &mut report,
            );
            assert_eq!(out, format!("[{token}]"), "the token is left as authored");
            let err = report
                .ensure_variable_names_given(Some(Path::new("/w/.devcontainer/devcontainer.json")))
                .expect_err("a lookup with no variable name must fail");
            assert_eq!(
                err.to_string(),
                format!(
                    "Configuration error: '{token}' in devcontainer.json can not be resolved \
                     because no environment variable name is given."
                )
            );
        }

        let mut report = SubstitutionReport::new();
        let out = VariableSubstitution::substitute_string(
            "[${localEnv:}][${containerEnv}][${LOCALENV}]",
            &context,
            &mut report,
        );
        assert_eq!(out, "[][${containerEnv}][${LOCALENV}]");
        report.ensure_variable_names_given(None)?;

        let with_container = context.clone().with_container_env(HashMap::new());
        let mut report = SubstitutionReport::new();
        VariableSubstitution::substitute_string("${containerEnv}", &with_container, &mut report);
        let err = report.ensure_variable_names_given(None).unwrap_err();
        assert!(
            err.to_string().ends_with(
                "'${containerEnv}' can not be resolved because no environment variable name is given."
            ),
            "{err}"
        );
        Ok(())
    }

    /// BEAD-8-T01: when container_env is None (pass 1, pre-probe), `${containerEnv:VAR}`
    /// must be preserved verbatim so a later containerSubstitute pass can resolve it.
    /// The upstream `replaceWithContext` (variableSubstitution.ts) has no case for
    /// containerEnv in pass 1 and falls through to `default: return match`.
    #[test]
    fn test_container_env_preserved_when_no_container_env_context() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "Environment: ${containerEnv:NODE_ENV}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        // Token must round-trip unchanged so a later pass can resolve it.
        assert_eq!(result, "Environment: ${containerEnv:NODE_ENV}");
        assert!(
            report
                .unknown_variables
                .contains(&"containerEnv:NODE_ENV".to_string()),
            "deferred containerEnv tokens should be reported as unknown (not resolved)"
        );
        assert!(!report.replacements.contains_key("containerEnv:NODE_ENV"));

        Ok(())
    }

    /// BEAD-8-T02: end-to-end three-pass composition — pass 1 preserves containerEnv tokens,
    /// pass 3 (with container_env populated) resolves them. Mixed with localEnv to confirm
    /// pass 1 still resolves the local-side tokens.
    #[test]
    fn test_container_env_three_pass_composition() -> anyhow::Result<()> {
        temp_env::with_var(
            "BEAD8_LOCAL",
            Some("from-local"),
            || -> anyhow::Result<()> {
                let temp_dir = TempDir::new()?;

                // Pass 1: container_env is None
                let pass1_ctx = SubstitutionContext::new(temp_dir.path())?;
                let mut report1 = SubstitutionReport::new();
                let input = "${localEnv:BEAD8_LOCAL}/${containerEnv:NODE_ENV}";
                let after_pass1 =
                    VariableSubstitution::substitute_string(input, &pass1_ctx, &mut report1);
                assert_eq!(after_pass1, "from-local/${containerEnv:NODE_ENV}");

                // Pass 3: container_env populated
                let mut container_env = HashMap::new();
                container_env.insert("NODE_ENV".to_string(), "production".to_string());
                let pass3_ctx =
                    SubstitutionContext::new(temp_dir.path())?.with_container_env(container_env);
                let mut report3 = SubstitutionReport::new();
                let after_pass3 =
                    VariableSubstitution::substitute_string(&after_pass1, &pass3_ctx, &mut report3);
                assert_eq!(after_pass3, "from-local/production");
                Ok(())
            },
        )
    }

    #[test]
    fn test_mixed_container_and_local_variables() -> anyhow::Result<()> {
        temp_env::with_var(
            "TEST_LOCAL",
            Some("local_value"),
            || -> anyhow::Result<()> {
                let temp_dir = TempDir::new()?;
                let mut container_env = HashMap::new();
                container_env.insert("TEST_CONTAINER".to_string(), "container_value".to_string());

                let context = SubstitutionContext::new(temp_dir.path())?
                    .with_container_workspace_folder("/workspaces/test".to_string())
                    .with_container_env(container_env);
                let mut report = SubstitutionReport::new();

                let input = "${localWorkspaceFolder} -> ${containerWorkspaceFolder}, ${localEnv:TEST_LOCAL} vs ${containerEnv:TEST_CONTAINER}";
                let result = VariableSubstitution::substitute_string(input, &context, &mut report);

                assert!(result.contains(&context.local_workspace_folder));
                assert!(result.contains("/workspaces/test"));
                assert!(result.contains("local_value"));
                assert!(result.contains("container_value"));
                assert_eq!(report.replacements.len(), 4);
                Ok(())
            },
        )
    }

    #[test]
    fn test_advanced_substitution_with_options() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let options = SubstitutionOptions {
            max_depth: 3,
            strict: false,
            enable_nested: true,
        };

        let input = "${localWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        )?;

        assert!(result.starts_with(&context.local_workspace_folder));
        assert!(result.ends_with("/src"));
        assert!(report.replacements.contains_key("localWorkspaceFolder"));
        assert!(report.passes >= 1); // Could be 1 or 2 depending on nested resolution logic

        Ok(())
    }

    #[test]
    fn test_single_pass_mode() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let options = SubstitutionOptions {
            max_depth: 3,
            strict: false,
            enable_nested: false, // Single-pass mode
        };

        let input = "${localWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        )?;

        assert!(result.starts_with(&context.local_workspace_folder));
        assert!(result.ends_with("/src"));
        assert!(report.replacements.contains_key("localWorkspaceFolder"));
        assert_eq!(report.passes, 1); // Single pass mode should always be 1

        Ok(())
    }

    #[test]
    fn test_nested_variable_substitution() -> anyhow::Result<()> {
        temp_env::with_var(
            "NESTED_TEST_VAR",
            Some("localWorkspaceFolder"),
            || -> anyhow::Result<()> {
                let temp_dir = TempDir::new()?;

                let mut context = SubstitutionContext::new(temp_dir.path())?;
                context.add_feature_var(
                    "dynamicVar".to_string(),
                    "${localEnv:NESTED_TEST_VAR}".to_string(),
                );

                let mut report = SubstitutionReport::new();
                let options = SubstitutionOptions::default();

                // This should resolve ${feature:dynamicVar} -> ${localEnv:NESTED_TEST_VAR} -> localWorkspaceFolder -> actual path
                let input = "${feature:dynamicVar}/src";
                let result = VariableSubstitution::substitute_string_advanced(
                    input,
                    &context,
                    &options,
                    &mut report,
                )?;

                // Should resolve to the literal string "localWorkspaceFolder/src" since the nested resolution
                // would resolve to the variable name, not the value
                assert_eq!(result, "localWorkspaceFolder/src");
                assert!(report.passes > 1);
                Ok(())
            },
        )
    }

    #[test]
    fn test_cycle_detection() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;

        // Create a circular reference: var1 -> var2 -> var1
        context.add_feature_var("var1".to_string(), "${feature:var2}".to_string());
        context.add_feature_var("var2".to_string(), "${feature:var1}".to_string());

        let mut report = SubstitutionReport::new();
        let options = SubstitutionOptions::default();

        let input = "${feature:var1}";
        let _result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        )?;

        // Should detect cycle and stop
        assert!(report.has_cycles());
        assert!(!report.cycle_warnings.is_empty());

        Ok(())
    }

    #[test]
    fn test_strict_mode_failure() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let options = SubstitutionOptions {
            max_depth: 3,
            strict: true,
            enable_nested: true,
        };

        let input = "${unknownVariable}";
        let result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        );

        assert!(result.is_err());
        assert!(report.has_errors());
        assert!(!report.failed_variables.is_empty());

        Ok(())
    }

    #[test]
    fn test_strict_mode_success() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let options = SubstitutionOptions {
            max_depth: 3,
            strict: true,
            enable_nested: true,
        };

        let input = "${localWorkspaceFolder}/src";
        let result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        )?;

        assert!(result.starts_with(&context.local_workspace_folder));
        assert!(result.ends_with("/src"));
        assert!(!report.has_errors());

        Ok(())
    }

    #[test]
    fn test_feature_variable_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        context.add_feature_var("customPath".to_string(), "/custom/feature/path".to_string());

        let mut report = SubstitutionReport::new();

        let input = "Path: ${feature:customPath}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Path: /custom/feature/path");
        assert!(report.replacements.contains_key("feature:customPath"));

        Ok(())
    }

    #[test]
    fn test_unknown_feature_variable() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let context = SubstitutionContext::new(temp_dir.path())?;
        let mut report = SubstitutionReport::new();

        let input = "Path: ${feature:unknownVar}";
        let result = VariableSubstitution::substitute_string(input, &context, &mut report);

        assert_eq!(result, "Path: ${feature:unknownVar}");
        assert!(
            report
                .unknown_variables
                .contains(&"feature:unknownVar".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_advanced_json_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;
        context.add_feature_var("version".to_string(), "1.0.0".to_string());

        let mut report = SubstitutionReport::new();
        let options = SubstitutionOptions::default();

        // Test complex JSON structure with various variable types
        let json_value = serde_json::json!({
            "workspace": "${localWorkspaceFolder}",
            "container_id": "${devcontainerId}",
            "feature_version": "${feature:version}",
            "paths": [
                "${localWorkspaceFolder}/src",
                "${localWorkspaceFolder}/tests"
            ],
            "config": {
                "base_path": "${localWorkspaceFolder}",
                "version": "${feature:version}"
            }
        });

        let result = VariableSubstitution::substitute_json_value_with_options(
            &json_value,
            &context,
            &options,
            &mut report,
        )?;

        // Verify substitutions were applied
        assert_eq!(result["workspace"], context.local_workspace_folder);
        assert_eq!(result["container_id"], context.devcontainer_id);
        assert_eq!(result["feature_version"], "1.0.0");

        if let Some(paths) = result["paths"].as_array() {
            assert_eq!(paths.len(), 2);
            assert!(
                paths[0]
                    .as_str()
                    .unwrap()
                    .starts_with(&context.local_workspace_folder)
            );
        }

        if let Some(config) = result["config"].as_object() {
            assert_eq!(config["base_path"], context.local_workspace_folder);
            assert_eq!(config["version"], "1.0.0");
        }

        assert!(report.has_substitutions());

        Ok(())
    }

    #[test]
    fn test_max_depth_reached() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let mut context = SubstitutionContext::new(temp_dir.path())?;

        // Create a chain that exceeds max depth
        context.add_feature_var("var1".to_string(), "${feature:var2}".to_string());
        context.add_feature_var("var2".to_string(), "${feature:var3}".to_string());
        context.add_feature_var("var3".to_string(), "${feature:var4}".to_string());
        context.add_feature_var("var4".to_string(), "final_value".to_string());

        let mut report = SubstitutionReport::new();
        let options = SubstitutionOptions {
            max_depth: 2, // Set low depth to trigger warning
            strict: false,
            enable_nested: true,
        };

        let input = "${feature:var1}";
        let _result = VariableSubstitution::substitute_string_advanced(
            input,
            &context,
            &options,
            &mut report,
        )?;

        // Should hit max depth and generate warning
        assert!(report.has_cycles());
        assert!(
            report
                .cycle_warnings
                .iter()
                .any(|w| w.contains("maximum depth"))
        );

        Ok(())
    }

    #[test]
    fn test_substitution_report_enhanced() {
        let mut report = SubstitutionReport::new();

        assert!(!report.has_substitutions());
        assert!(!report.has_errors());
        assert!(!report.has_cycles());
        assert_eq!(report.passes, 0);

        report.add_replacement("var1".to_string(), "value1".to_string());
        report.add_unknown_variable("var2".to_string());
        report.add_failed_variable("var3".to_string());
        report.add_cycle_warning("Cycle detected".to_string());
        report.increment_passes();

        assert!(report.has_substitutions());
        assert!(report.has_errors());
        assert!(report.has_cycles());
        assert_eq!(report.passes, 1);

        assert_eq!(report.replacements.len(), 1);
        assert_eq!(report.unknown_variables.len(), 1);
        assert_eq!(report.failed_variables.len(), 1);
        assert_eq!(report.cycle_warnings.len(), 1);
    }
}
