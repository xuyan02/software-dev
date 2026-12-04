use std::path::PathBuf;

use std::collections::BTreeSet;
use std::io::{Read, Write};

use anyhow::{Context, Result, bail};
use arche_core::snapshot::Snapshot;
use arche_core::{
    CommentFilter, CommitHash, DocFieldKind, Object, ObjectHash, PropertyAccess, PropertyValue,
    Repository, SymbolHash, frequency_display, frequency_slug, function_type_display,
    function_type_slug, parse_frequency, parse_function_type, parse_priority, priority_display,
    priority_slug,
};
use arche_server::{ServerOptions, StdioIdentity, serve, serve_stdio};
use clap::{Parser, Subcommand, ValueEnum};

mod help;

#[derive(Debug, Parser)]
#[command(
    name = "arche",
    version,
    about = "A versioned design repository",
    long_about = "Arche is a versioned design repository for technical, requirement and concept \
design objects. Documents are object fields; Arche does not parse source ASTs.",
    after_help = "Run `arche help` for full built-in documentation: objects, fields, design, \
writing, writing-detail, kinds, naming, technical, requirement, concept, interaction, \
interaction-system, interaction-flow, interaction-<kind>, staging, source, remote, examples.",
    disable_help_subcommand = true
)]
struct Cli {
    /// Run as if arche was started in DIR.
    #[arg(short = 'C', long = "repo", global = true, value_name = "DIR")]
    repo: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

/// Field arguments shared by `create` and `update`.
///
/// `arche update` accepts the same dedicated field flags as `arche create`.
/// Scalars and references each use their property flag, such as `--display-name`,
/// `--user`, `--protagonist`, `--supporter`, and `--function`.
#[derive(Debug, clap::Args)]
struct ObjectFieldArgs {
    /// Parent qname for nested objects.
    #[arg(long)]
    parent: Option<String>,
    /// Namespace qname for a code type or function.
    #[arg(long)]
    namespace: Option<String>,
    /// Canonical prototype text; required for technical-method.
    #[arg(long)]
    prototype: Option<String>,
    /// Source span (`path:start-end`) for a code element or Part.
    #[arg(long)]
    source: Option<String>,
    /// Source file qname for a code type or function.
    #[arg(long)]
    file: Option<String>,
    /// Module qname for a code type or function.
    #[arg(long)]
    module: Option<String>,
    /// Positioning text for `position` fields, for example `requirement-system`.
    #[arg(long)]
    position: Option<String>,
    /// Application form text for `requirement-system`, for example `Web 应用`.
    #[arg(long)]
    app_form: Option<String>,
    /// Using-user qname for `requirement-system`; repeatable.
    #[arg(long = "user")]
    users: Vec<String>,
    /// Requirement story protagonist qname.
    #[arg(long)]
    protagonist: Option<String>,
    /// Requirement story supporter qname; repeatable.
    #[arg(long = "supporter", alias = "supporting-user")]
    supporters: Vec<String>,
    /// Requirement story function qname; repeatable.
    #[arg(long = "function")]
    functions: Vec<String>,
    /// Display name for a requirement object.
    #[arg(long)]
    display_name: Option<String>,
    /// Requirement function type: operation, action, display, or notification.
    #[arg(long = "type")]
    function_type: Option<String>,
    /// Interaction medium: ui or cli.
    #[arg(long)]
    medium: Option<String>,
    /// Requirement system qname for interaction-system.
    #[arg(long)]
    requirement_system: Option<String>,
    /// Entry interaction object qname for interaction-system.
    #[arg(long)]
    entry: Option<String>,
    /// Tooltip anchor element qname.
    #[arg(long)]
    anchor: Option<String>,
    /// Dialog modal flag (`true` or `false`).
    #[arg(long)]
    modal: Option<bool>,
    /// Interaction flow description.
    #[arg(long)]
    description: Option<String>,
    /// Interaction element/container note; repeatable and replaces the list.
    #[arg(long = "note")]
    notes: Vec<String>,
    /// Interaction flow element qname; repeatable and replaces the list.
    #[arg(long = "element")]
    elements: Vec<String>,
    /// Hidden compatibility JSON for interaction elements.
    #[arg(long, hide = true)]
    properties: Option<String>,
    /// Visible text for button/link/badge/text.
    #[arg(long)]
    text: Option<String>,
    /// Field or control label.
    #[arg(long)]
    label: Option<String>,
    /// Static text content.
    #[arg(long)]
    content: Option<String>,
    /// Empty-value hint.
    #[arg(long)]
    placeholder: Option<String>,
    /// Fixed options or data-source description.
    #[arg(long)]
    options_description: Option<String>,
    /// Table column label; repeatable.
    #[arg(long = "column")]
    columns: Vec<String>,
    /// Rich-text formatting capability; repeatable.
    #[arg(long = "toolbar")]
    toolbar: Vec<String>,
    /// Validation rule or message.
    #[arg(long)]
    validation: Option<String>,
    /// Date/time display format.
    #[arg(long)]
    format: Option<String>,
    /// Code-editor language.
    #[arg(long)]
    language: Option<String>,
    /// Whether the field is required.
    #[arg(long)]
    required: Option<bool>,
    /// Default value for the concrete type.
    #[arg(long = "default")]
    default_value: Option<String>,
    /// Numeric minimum.
    #[arg(long)]
    min: Option<i64>,
    /// Numeric maximum.
    #[arg(long)]
    max: Option<i64>,
    /// Numeric step.
    #[arg(long)]
    step: Option<i64>,
    /// Whether multiple values are allowed.
    #[arg(long)]
    multiple: Option<bool>,
    /// Table/list/tree selection: none, single, or multiple.
    #[arg(long)]
    selection: Option<String>,
    /// Accepted file type; repeatable.
    #[arg(long = "accept")]
    accept: Vec<String>,
    /// Maximum file size in bytes.
    #[arg(long)]
    max_size: Option<u64>,
    /// Visible textarea rows.
    #[arg(long)]
    rows: Option<u32>,
    /// Pagination page size.
    #[arg(long)]
    page_size: Option<u32>,
    /// Divider orientation: horizontal or vertical.
    #[arg(long)]
    orientation: Option<String>,
    /// Chart type: line, bar, pie, area, or scatter.
    #[arg(long)]
    chart_type: Option<String>,
    /// Data description.
    #[arg(long)]
    data_description: Option<String>,
    /// Chart axes description.
    #[arg(long)]
    axes_description: Option<String>,
    /// Progress value description.
    #[arg(long)]
    value_description: Option<String>,
    /// List item description.
    #[arg(long)]
    item_description: Option<String>,
    /// Tree node description.
    #[arg(long)]
    node_description: Option<String>,
    /// CLI mode prompt text.
    #[arg(long)]
    prompt_text: Option<String>,
    /// CLI mode root command qname; repeatable.
    #[arg(long = "command")]
    commands: Vec<String>,
    /// Command parameter JSON; repeatable.
    #[arg(long = "parameter")]
    parameters: Vec<String>,
    /// Requirement function precondition; repeatable and replaces the list.
    #[arg(long = "precondition")]
    preconditions: Vec<String>,
    /// Requirement function input; repeatable and replaces the list.
    #[arg(long = "input")]
    inputs: Vec<String>,
    /// Requirement function output; repeatable and replaces the list.
    #[arg(long = "output")]
    outputs: Vec<String>,
    /// Requirement function effect; repeatable and replaces the list.
    #[arg(long = "effect")]
    effects: Vec<String>,
    /// Requirement story frequency: always, often, sometimes, or rarely.
    #[arg(long)]
    frequency: Option<String>,
    /// Requirement user age.
    #[arg(long)]
    age: Option<String>,
    /// Requirement user occupation or role.
    #[arg(long, visible_alias = "role-name")]
    occupation: Option<String>,
    /// Requirement user priority: core, primary, secondary, or peripheral.
    #[arg(long)]
    priority: Option<String>,
    /// Requirement user situation; repeatable.
    #[arg(long = "situation")]
    situations: Vec<String>,
    /// Requirement user hobby; repeatable.
    #[arg(long = "hobby")]
    hobbies: Vec<String>,
    /// Requirement user need; repeatable.
    #[arg(long = "need")]
    needs: Vec<String>,
    /// Requirement story qname for the user's stories; repeatable.
    #[arg(long = "story")]
    stories: Vec<String>,
    /// Apply a JSON object, path, or `-` for stdin. JSON wins over other flags.
    #[arg(long, value_name = "FILE|JSON")]
    json: Option<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CheckSpace {
    /// Requirement users, stories, systems, modules, and functions.
    Requirement,
    /// Interaction systems, surfaces, elements and flows.
    Interaction,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show built-in documentation for objects, fields and workflows.
    Help {
        /// Topic: objects, fields, technical, requirement, interaction, concept,
        /// staging, source, remote, examples.
        topic: Option<String>,
    },
    /// Create a new Arche repository.
    Init {
        /// Directory to initialize. Defaults to the current directory.
        #[arg(value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Source Git repository URL.
        #[arg(long)]
        source: Option<String>,
    },
    /// Clone a local Arche repository.
    Clone {
        /// Local remote repository path.
        remote: String,
        /// Destination directory.
        dir: Option<PathBuf>,
        /// Branch to check out.
        #[arg(long)]
        branch: Option<String>,
        /// Override the source Git URL inherited from the remote repository.
        #[arg(long)]
        source: Option<String>,
    },
    /// Serve repositories over HTTP or stdio.
    Serve {
        /// Directory containing Arche repositories.
        #[arg(long)]
        root: PathBuf,
        /// HTTP listen address.
        #[arg(long, default_value = "127.0.0.1:7700")]
        listen: String,
        /// Optional bearer token.
        #[arg(long)]
        token: Option<String>,
        /// Token allowed to move protected branches.
        #[arg(long)]
        admin_token: Option<String>,
        /// Branch only the admin may move; repeat for each branch.
        ///
        /// The values given are the whole set: `--protect release` protects `release`
        /// alone, replacing the default `main` rather than adding to it. The set that
        /// took effect is printed when the server starts, and a value that is not a
        /// branch name is refused at startup.
        #[arg(long = "protect", default_value = "main", value_name = "BRANCH")]
        protect: Vec<String>,
        /// Serve one repository over stdin/stdout for SSH.
        #[arg(long)]
        stdio: bool,
        /// This stdio session is the admin, so it may move a protected branch.
        ///
        /// Not a client credential: whoever starts the process decides it - in the
        /// deployed SSH access, the per-key `sshd` forced command - and no command of the
        /// session can change it.
        #[arg(long)]
        admin: bool,
    },
    /// Remote operations.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Branch operations.
    Branch {
        #[command(subcommand)]
        command: BranchCommand,
    },
    /// Switch branches.
    Checkout {
        /// Branch name.
        branch: String,
        /// Create the branch at HEAD before switching.
        #[arg(short = 'b')]
        create: bool,
        /// Discard index and worktree changes instead of refusing the switch.
        #[arg(long)]
        force: bool,
    },
    /// Push to the configured remote.
    Push {
        /// Allow non-fast-forward ref updates.
        #[arg(long)]
        force: bool,
    },
    /// Fetch from the configured remote.
    Fetch,
    /// Fast-forward or rebase the local branch from the configured remote.
    Pull {
        /// Rebase local commits onto the remote branch when histories diverged.
        #[arg(long)]
        rebase: bool,
        /// With --rebase, stop before merging: keep local work on a backup
        /// branch and reset the worktree to the remote tip for manual reapply.
        #[arg(long)]
        manual: bool,
        /// Discard the local branch commit, index and worktree, then reset the
        /// current branch to origin/<branch>.
        #[arg(long)]
        discard: bool,
        /// With --rebase, rebase onto the remote tip of another branch instead of
        /// this branch's own. Merging is a fast-forward, so a branch that fell
        /// behind its merge request's target only merges after this brings the
        /// target's commits in.
        #[arg(long)]
        onto: Option<String>,
    },
    /// Source Git worktree operations.
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },
    /// Create a design object.
    #[command(after_help = "Kinds:\n  \
technical-*: technical-system, technical-module, technical-layer, technical-namespace, \
technical-class, technical-struct, technical-enum, technical-interface, technical-mixin, \
technical-function, technical-method, technical-part\n  \
requirement-*: requirement-user, requirement-story, requirement-system, requirement-module, \
requirement-function\n  \
interaction-*: interaction-system, interaction-flow, interaction-flow-directory, and \
interaction-<element> for every element kind (page, panel, dialog, button, input, list, \
table, form, menu, notification, tooltip, command, mode, ... - run \
`arche help interaction` for the list)\n\
All named objects take --name <name>; technical-method is unnamed (--prototype). \
Requirement user, story, system, module and function take --display-name; every interaction \
element requires --display-name and --position, interaction-system requires \
--requirement-system, interaction-tooltip requires --anchor, interaction-flow requires \
--function and --description. Use --json FILE to pass all fields at once. \
Run `arche help technical`, `arche help requirement` or `arche help interaction` for qnames \
and fields.")]
    Create {
        /// Object kind, for example technical-system or requirement-user.
        kind: String,
        /// Local object name / requirement role id. Required for all named objects.
        #[arg(long)]
        name: Option<String>,
        /// Place the new object before this anchor. A field qname appends to the
        /// end of that list (or fills an empty object field); an item qname
        /// inserts before that item.
        #[arg(long)]
        at: Option<String>,
        #[command(flatten)]
        fields: ObjectFieldArgs,
    },
    /// Update fields of an existing design object.
    #[command(
        after_help = "Accepts the same field flags as `arche create`. Scalars are \
replaced; --situation/--hobby/--need add list items; --story replaces the stories list. \
Scalar fields and references use their dedicated flags, for example --display-name, \
--user, --protagonist, --supporter, or --function. Use --json FILE|JSON to update \
all fields at once; JSON wins over flags. Parent and prototype are part of object identity \
and cannot be updated."
    )]
    Update {
        /// Existing object qname.
        qname: String,
        #[command(flatten)]
        fields: ObjectFieldArgs,
    },
    /// Structure membership operations.
    Structure {
        #[command(subcommand)]
        command: StructureCommand,
    },
    /// Comment operations.
    Comment {
        #[command(subcommand)]
        command: CommentCommand,
    },
    /// Concept operations.
    Concept {
        #[command(subcommand)]
        command: ConceptCommand,
    },
    /// Requirement operations.
    Requirement {
        #[command(subcommand)]
        command: RequirementCommand,
    },
    /// Show one object or a subtree by qname.
    Show {
        /// Qualified name, for example technical/app.
        qname: String,
        /// Output format: text, json, or md.
        #[arg(long, default_value = "text")]
        format: String,
        /// Render the whole subtree as one Markdown document.
        #[arg(long)]
        recursive: bool,
        /// Annotate each field and document paragraph with its qname in Markdown.
        #[arg(long = "with-qname")]
        with_qname: bool,
        /// Read from a branch, remote-tracking branch or commit instead of the worktree.
        #[arg(long = "ref")]
        reference: Option<String>,
    },
    /// Upload a PNG into a document paragraph list.
    Upload {
        /// Owner qname of the document field.
        qname: String,
        /// Document field qname, for example ui-mockups or body.
        #[arg(long)]
        field: String,
        /// Local PNG file.
        #[arg(long)]
        file: PathBuf,
        /// Optional topic title. When set, creates a topic whose body holds the image.
        #[arg(long)]
        title: Option<String>,
    },
    /// Download a DocumentImage to a local file.
    Download {
        /// DocumentImage qname.
        qname: String,
        /// Destination file.
        #[arg(long)]
        file: PathBuf,
    },
    /// List all object qnames.
    Ls,
    /// Search objects by qname, name, kind, design presence, or document text.
    Search {
        /// Text matched against qname and name.
        query: Option<String>,
        /// Object kinds, for example technical-system or requirement-function.
        #[arg(long)]
        kind: Vec<String>,
        /// Only objects with document fields.
        #[arg(long = "has-design")]
        has_design: bool,
        /// Text matched against document text.
        #[arg(long)]
        text: Option<String>,
    },
    /// Validate every Arche repository. Only the requirement space is checked for now.
    Check {
        /// Check one Arche repository instead of every space.
        #[arg(value_enum)]
        space: Option<CheckSpace>,
        /// Require every UI interaction element to have at least one mockup.
        #[arg(long = "require-ui-mockups")]
        require_ui_mockups: bool,
    },
    /// Stage worktree objects.
    Add {
        /// Stage every worktree change.
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Stage objects for one source file path.
        #[arg(long)]
        file: Option<String>,
        /// Stage objects for one source directory path.
        #[arg(long)]
        directory: Option<String>,
        /// Object qnames to stage.
        qnames: Vec<String>,
    },
    /// Restore index entries from HEAD.
    Unstage {
        /// Restore objects for one source file path.
        #[arg(long)]
        file: Option<String>,
        /// Restore objects for one source directory path.
        #[arg(long)]
        directory: Option<String>,
        /// Object qnames to unstage.
        qnames: Vec<String>,
    },
    /// Show repository status.
    Status {
        /// Print only unstaged changes, one per line.
        #[arg(long)]
        porcelain: bool,
        /// Include kind and source in porcelain output.
        #[arg(long)]
        detail: bool,
    },
    /// Compare snapshots.
    Diff {
        /// Compare index against HEAD instead of worktree against index.
        #[arg(long)]
        staged: bool,
        /// Compare the worktree against a branch, remote-tracking branch or commit.
        #[arg(long = "ref")]
        reference: Option<String>,
    },
    /// Commit the index.
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        allow_empty: bool,
        /// Commit author recorded in the commit record.
        #[arg(long, default_value = "arche")]
        author: String,
    },
    /// Reset index and optionally worktree to HEAD.
    Reset {
        #[arg(long)]
        hard: bool,
        /// Only reset these qnames in the index.
        qnames: Vec<String>,
    },
    /// Apply a batch JSON plan.
    Batch {
        /// Batch JSON plan file.
        #[arg(long)]
        json: String,
    },
    /// Remove design objects from the worktree.
    Rm {
        /// Object qnames to remove.
        qnames: Vec<String>,
        /// Remove objects even when still referenced.
        #[arg(long)]
        force: bool,
        /// Also remove all descendant objects.
        #[arg(long)]
        recursive: bool,
    },
    /// Remove unreachable loose objects.
    Gc,
    /// Merge loose records and existing packs into one pack file.
    Repack {
        /// Write a legacy v1 pack without the tail index.
        #[arg(long)]
        legacy: bool,
    },
    /// Show commit history.
    Log {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
enum StructureCommand {
    /// Assign a top-level element to a system, module, or layer.
    Assign {
        /// Element qname.
        qname: String,
        /// Owning system, module, or layer qname.
        #[arg(long)]
        parent: String,
    },
    /// List systems, modules, layers and their members.
    List,
    /// List top-level elements without a system or module.
    Unassigned,
    /// Validate membership.
    Check,
}

#[derive(Debug, Subcommand)]
enum CommentCommand {
    /// Add a comment to an object.
    Add {
        /// Target object qname.
        target: String,
        /// Comment text; `-` reads it from stdin.
        text: String,
    },
    /// List comments.
    List {
        /// Target qname. With --subtree, include every qname below it.
        target: Option<String>,
        /// Include the target's descendants, fields and anchored positions.
        #[arg(long)]
        subtree: bool,
        /// Only comments that still need an answer.
        #[arg(long)]
        open: bool,
        /// Include the comments another writer cleared, which `comment restore`
        /// takes an id from.
        #[arg(long)]
        cleared: bool,
    },
    /// Resolve a comment.
    Resolve {
        /// Comment id.
        id: u64,
        /// Conclusion written when resolving; `-` reads it from stdin.
        #[arg(long)]
        conclusion: String,
        /// Agent that wrote the conclusion.
        #[arg(long)]
        agent: String,
    },
    /// Clear comments for one target, or all comments when no target is given.
    Clear {
        /// Target object qname.
        target: Option<String>,
        /// Agent that wrote the clear.
        #[arg(long, default_value = "arche")]
        agent: String,
    },
    /// Bring a cleared comment back.
    Restore {
        /// Comment id, as `comment list --cleared` shows it.
        id: u64,
        /// Agent that wrote the restore.
        #[arg(long, default_value = "arche")]
        agent: String,
    },
}

#[derive(Debug, Subcommand)]
enum ConceptCommand {
    /// Create a concept directory.
    Mkdir {
        /// Directory qname under concept/domain, concept/requirement, or concept/technical.
        qname: String,
    },
    /// Create a concept.
    Create {
        /// Concept qname.
        qname: String,
        /// Display name. Defaults to the last path segment.
        #[arg(long)]
        name: Option<String>,
        /// Concept explanation text.
        #[arg(long)]
        explanation: String,
    },
    /// List concepts.
    List,
}

#[derive(Debug, Subcommand)]
enum RequirementCommand {
    /// Legacy requirement creation; use `arche create requirement-*`.
    #[command(hide = true)]
    Create {
        #[command(subcommand)]
        command: RequirementCreateCommand,
    },
    /// List requirement objects.
    List {
        /// Filter by object kind, for example requirement-function.
        #[arg(long)]
        kind: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RequirementCreateCommand {
    User {
        /// Role-representative local id, for example project-sponsor.
        name: String,
        /// The fictional persona's name for display.
        #[arg(long)]
        display_name: String,
    },
    Story {
        name: String,
    },
    System {
        name: String,
    },
    Module {
        #[arg(long)]
        parent: String,
        name: String,
    },
    Function {
        #[arg(long)]
        parent: String,
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum BranchCommand {
    /// List branches.
    List {
        /// List the branches fetched from the configured remote, with the commit each one
        /// points at, instead of the local branches.
        ///
        /// "Does the remote have this branch, and at which commit" is a question Foundry asks
        /// before every push (`crates/agent-runtime/src/arche_upload.rs`). Reading
        /// `.arche/refs/remotes/origin/<branch>` answered it from the repository layout
        /// instead, so the ref format was known to a caller outside this crate, and a missing
        /// file was indistinguishable from a branch the remote does not have.
        #[arg(long)]
        remote: bool,
    },
    /// Create a branch at HEAD.
    Create { name: String },
    /// Delete a branch.
    Delete { name: String },
}

#[derive(Debug, Subcommand)]
enum RemoteCommand {
    /// Set the local remote path.
    Add { path: String },
    /// Show the configured remote.
    Show,
}

#[derive(Debug, Subcommand)]
enum SourceCommand {
    /// Clone or fetch the source Git repository and ensure the worktree.
    Fetch,
    /// Check out a source branch or commit.
    Checkout {
        /// Git ref, branch, tag, or commit.
        git_ref: String,
    },
    /// Ensure the workspace-root source worktree exists.
    Worktree,
    /// Show source worktree status.
    Status,
    /// List tracked source files.
    Ls,
    /// Print one tracked source file.
    Cat {
        /// Source path.
        path: String,
    },
    /// Align TechnicalFile objects with tracked source files.
    Sync,
    /// Show source changes since the design baseline.
    Changes {
        /// Base Git ref; defaults to the design baseline commit.
        #[arg(long)]
        base: Option<String>,
    },
    /// Record the read-only source Git URL.
    SetUrl {
        /// Source Git URL.
        url: String,
    },
}

#[cfg(unix)]
fn reset_sigpipe() {
    // Match normal Unix CLI behaviour: a closed `head`/`tail` pipe terminates
    // the process instead of panicking inside `println!`.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn reset_sigpipe() {}

fn main() -> Result<()> {
    reset_sigpipe();
    let cli = Cli::parse();
    if let Some(dir) = &cli.repo {
        std::env::set_current_dir(dir)
            .with_context(|| format!("change directory to {}", dir.display()))?;
    }
    match cli.command {
        Command::Help { topic } => {
            help::print(topic.as_deref())?;
        }
        Command::Init { dir, source } => {
            let repo = Repository::init_with_source(
                dir.unwrap_or_else(|| PathBuf::from(".")),
                source.as_deref(),
            )?;
            println!("Initialized Arche repository at {}", repo.dir().display());
        }
        Command::Clone {
            remote,
            dir,
            branch,
            source,
        } => {
            let repo = arche_client::clone_from(
                &remote,
                dir.unwrap_or_else(|| PathBuf::from(".")),
                branch.as_deref(),
            )?;
            if let Some(source) = source {
                repo.set_source_url(&source)?;
            }
            println!("Cloned Arche repository into {}", repo.root().display());
        }
        Command::Serve {
            root,
            listen,
            token,
            admin_token,
            protect,
            stdio,
            admin,
        } => {
            // One set of options for both transports: the policy - which branches only
            // the admin may move - is the same value either way, so a push is judged by
            // one rule; a stdio session adds who it is, because it has no request header
            // to carry a token in.
            let options = ServerOptions::new(root)
                .listen(listen)
                .token(token)
                .admin_token(admin_token)
                .protected(protect);
            if stdio {
                // A stdio session has no request header to present a token in: its
                // identity is the process that started it (`--admin`, the per-key forced
                // command in the deployed SSH access). A token configured here could
                // never be presented, so it is refused rather than silently dropped - a
                // policy that is not applied must not look applied.
                if options.token.is_some() || options.admin_token.is_some() {
                    bail!(
                        "--token and --admin-token are HTTP credentials; a stdio session's identity is the account that started it (--admin)"
                    );
                }
                let identity = if admin {
                    StdioIdentity::Admin
                } else {
                    StdioIdentity::Client
                };
                serve_stdio(&options, identity)?;
            } else {
                if admin {
                    bail!(
                        "--admin is a stdio session's identity; over HTTP the admin is the bearer token (--admin-token)"
                    );
                }
                serve(&options)?;
            }
        }
        Command::Remote { command } => {
            let repo = Repository::open(".")?;
            match command {
                RemoteCommand::Add { path } => repo.set_remote(&path)?,
                RemoteCommand::Show => {
                    println!("{}", repo.remote_url().unwrap_or("-"));
                }
            }
        }
        Command::Branch { command } => {
            let repo = Repository::open(".")?;
            match command {
                BranchCommand::List { remote: false } => {
                    let current = repo.current_branch()?;
                    for branch in repo.branch_list()? {
                        if branch == current {
                            println!("* {branch}");
                        } else {
                            println!("  {branch}");
                        }
                    }
                }
                BranchCommand::List { remote: true } => {
                    // One line per fetched branch, `<name>\t<commit>`: the same two values
                    // `Repository::remote_branches` reads in one pass, so a caller asking
                    // "which commit is `origin/main` at" does not read the ref files itself.
                    for (branch, hash) in repo.remote_branches()? {
                        println!("{branch}\t{}", hash.to_hex());
                    }
                }
                BranchCommand::Create { name } => repo.branch_create(&name)?,
                BranchCommand::Delete { name } => repo.branch_delete(&name)?,
            }
        }
        Command::Checkout {
            branch,
            create,
            force,
        } => {
            Repository::open(".")?.checkout_with(&branch, create, force)?;
        }
        Command::Push { force } => {
            arche_client::push(&Repository::open(".")?, force)?;
        }
        Command::Fetch => {
            arche_client::fetch(&Repository::open(".")?)?;
        }
        Command::Pull {
            rebase,
            manual,
            discard,
            onto,
        } => {
            let repo = Repository::open(".")?;
            if let Some(onto) = onto {
                if discard || manual {
                    bail!("--onto cannot be combined with --discard or --manual");
                }
                arche_client::pull_onto(&repo, &onto)?;
                return Ok(());
            }
            if discard {
                if rebase || manual {
                    bail!("--discard cannot be combined with --rebase or --manual");
                }
                // One exit code, one answer: the command fails when the remote does not
                // have this branch, because nothing was discarded in that case (see
                // `arche_client::pull_discard`).
                arche_client::pull_discard(&repo)?;
            } else {
                let outcome = arche_client::pull(&repo, rebase, manual)?;
                if let arche_client::PullOutcome::ManualRebase {
                    backup,
                    local_changes,
                } = outcome
                {
                    println!("local work preserved on branch {backup}");
                    println!("local changes: {}", local_changes.join(", "));
                    println!("worktree reset to origin; reapply changes with:");
                    println!("  arche diff --ref {backup}");
                    println!("  arche show <qname> --ref {backup} --format json");
                    println!("then arche add -A && arche commit -m <message> && arche push");
                }
            }
        }
        Command::Source { command } => {
            let repo = Repository::open(".")?;
            match command {
                SourceCommand::Fetch => {
                    repo.source_fetch()?;
                    println!("{}", repo.root().display());
                }
                SourceCommand::Checkout { git_ref } => {
                    repo.source_checkout(&git_ref)?;
                }
                SourceCommand::Worktree => {
                    println!("{}", repo.source_worktree()?.display());
                }
                SourceCommand::Status => {
                    print!("{}", repo.source_status()?);
                }
                SourceCommand::Ls => {
                    for path in repo.source_ls()? {
                        println!("{path}");
                    }
                }
                SourceCommand::Cat { path } => {
                    print!("{}", repo.source_cat(&path)?);
                }
                SourceCommand::Sync => {
                    let count = repo.source_sync()?;
                    println!("synced {count} source files");
                }
                SourceCommand::Changes { base } => {
                    print!("{}", repo.source_changes(base.as_deref())?);
                }
                SourceCommand::SetUrl { url } => {
                    repo.set_source_url(&url)?;
                }
            }
        }
        Command::Create {
            kind,
            name,
            at,
            fields,
        } => {
            let repo = Repository::open(".")?;
            if let Some(element_kind) = interaction_element_kind(&kind) {
                interaction_data_patch(element_kind, &fields)?;
            } else if interaction_data_flags_present(&fields) {
                bail!("interaction fields only apply to interaction objects");
            }
            let json = fields.json.as_deref().map(read_json_value).transpose()?;
            let json_display_name = json.as_ref().and_then(json_display_name);
            let display_name = fields.display_name.as_deref().or(json_display_name);
            let json_function_type = if kind == "requirement-function" {
                json.as_ref().and_then(json_function_type)
            } else {
                None
            };
            let function_type = json_function_type.or(fields.function_type.as_deref());
            // Every field flag is checked against the kind before the first record is
            // written: a flag the kind cannot hold used to be accepted, exit 0 and be
            // dropped, while the same flag on `arche update` was an error.
            validate_create_flags(&kind, &fields)?;
            let qname = if kind == "requirement-user" {
                if fields.function_type.is_some() {
                    bail!("--type only applies to requirement-function");
                }
                let name = name
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("requirement-user requires --name <role-id>"))?;
                let display_name = display_name.ok_or_else(|| {
                    anyhow::anyhow!(
                        "requirement-user requires --display-name <假想角色姓名> or JSON display_name"
                    )
                })?;
                let (qname, _) = repo.create_requirement_user(name, display_name)?;
                let qname_text = repo.resolve(qname)?;
                apply_user_fields(&repo, &qname_text, &fields)?;
                qname
            } else {
                create_object(
                    &repo,
                    &kind,
                    name.as_deref(),
                    fields.parent.as_deref(),
                    fields.namespace.as_deref(),
                    fields.prototype.as_deref(),
                    fields.source.as_deref(),
                    fields.file.as_deref(),
                    fields.module.as_deref(),
                    display_name,
                    function_type,
                    fields.medium.as_deref(),
                    fields.requirement_system.as_deref(),
                    fields.anchor.as_deref(),
                    fields.modal,
                    fields.description.as_deref(),
                    fields.functions.first().map(String::as_str),
                )?
                .0
            };
            let qname_text = repo.resolve(qname)?;
            // The object is in the worktree at this point, and everything below still
            // runs against it. A step that fails used to leave the object behind with an
            // error that said nothing about it: the caller retried the same command and
            // hit "already exists" for a qname it never saw created. The error now says
            // the object exists and how to remove it.
            apply_created_fields(&repo, &qname_text, &fields, json.as_ref(), at.as_deref())
                .with_context(|| {
                    format!(
                        "{qname_text} was created before this error; remove it with `arche rm {qname_text}` if it should not stay"
                    )
                })?;
            let hash = repo.find_by_qname(&qname_text)?;
            println!("{qname_text}");
            println!("object {}", hash.to_hex());
        }
        Command::Update { qname, fields } => {
            let repo = Repository::open(".")?;
            update_object(&repo, &qname, &fields)?;
            let (hash, _) = repo.show_qname(&qname)?;
            println!("{qname}");
            println!("object {}", hash.to_hex());
        }
        Command::Structure { command } => {
            let repo = Repository::open(".")?;
            match command {
                StructureCommand::Assign { qname, parent } => {
                    repo.assign_member(&qname, &parent)?;
                }
                StructureCommand::List => {
                    for (owner, members) in repo.structure_list()? {
                        println!("{owner}");
                        for member in members {
                            println!("\t{member}");
                        }
                    }
                }
                StructureCommand::Unassigned => {
                    for qname in repo.unassigned_members()? {
                        println!("{qname}");
                    }
                }
                StructureCommand::Check => {
                    let errors = repo.membership_check()?;
                    if errors.is_empty() {
                        println!("ok");
                    } else {
                        for error in errors {
                            println!("{error}");
                        }
                        bail!("structure check failed");
                    }
                }
            }
        }
        Command::Comment { command } => {
            let repo = Repository::open(".")?;
            match command {
                CommentCommand::Add { target, text } => {
                    let text = read_text_argument(&text)?;
                    let comment = repo.comment_add(&target, &text)?;
                    println!("comment {}", comment.id);
                }
                CommentCommand::List {
                    target,
                    subtree,
                    open,
                    cleared,
                } => {
                    let filter = CommentFilter {
                        open_only: open,
                        cleared,
                    };
                    let comments = match (subtree, target.as_deref()) {
                        (true, Some(target)) => repo.comment_list_subtree(target, filter)?,
                        (true, None) => repo.comment_list(None, filter)?,
                        (false, target) => repo.comment_list(target, filter)?,
                    };
                    for comment in comments {
                        let state = if comment.deleted {
                            "cleared"
                        } else if comment.resolved {
                            "resolved"
                        } else {
                            "open"
                        };
                        println!(
                            "{}\t{}\t{}\t{}",
                            comment.id, state, comment.target, comment.body
                        );
                        // Who wrote the state that is shown: a cleared comment is
                        // attributed to the workspace that cleared it (also when the
                        // tombstone arrived from another one), and a state written
                        // later than the comment - a resolve, a restore - to whoever
                        // wrote it.
                        if comment.deleted {
                            println!("  cleared by {}", comment.updated_by);
                        } else if comment.updated_by != comment.created_by {
                            println!("  last written by {}", comment.updated_by);
                        }
                        if !comment.conclusion.is_empty() {
                            println!(
                                "  conclusion (by {}): {}",
                                comment.resolved_by, comment.conclusion
                            );
                        }
                    }
                }
                CommentCommand::Resolve {
                    id,
                    conclusion,
                    agent,
                } => {
                    let conclusion = read_text_argument(&conclusion)?;
                    repo.comment_resolve(id, &conclusion, &agent)?;
                }
                CommentCommand::Clear { target, agent } => {
                    let count = repo.comment_clear(target.as_deref(), &agent)?;
                    println!("cleared {count} comment(s)");
                }
                CommentCommand::Restore { id, agent } => {
                    let comment = repo.comment_restore(id, &agent)?;
                    println!("restored {}", comment.id);
                }
            }
        }
        Command::Concept { command } => {
            let repo = Repository::open(".")?;
            match command {
                ConceptCommand::Mkdir { qname } => {
                    let (qname, hash) = repo.concept_mkdir(&qname)?;
                    println!("{}", repo.resolve(qname)?);
                    println!("object {}", hash.to_hex());
                }
                ConceptCommand::Create {
                    qname,
                    name,
                    explanation,
                } => {
                    let name = name.unwrap_or_else(|| {
                        qname
                            .rsplit_once('/')
                            .map(|(_, name)| name.to_owned())
                            .unwrap_or_else(|| qname.clone())
                    });
                    let (qname, hash) = repo.concept_create(&qname, &name, &explanation)?;
                    println!("{}", repo.resolve(qname)?);
                    println!("object {}", hash.to_hex());
                }
                ConceptCommand::List => {
                    for (qname, concept) in repo.concept_list()? {
                        println!("{}\t{}", repo.resolve(qname)?, concept.display_name());
                    }
                }
            }
        }
        Command::Requirement { command } => {
            let repo = Repository::open(".")?;
            match command {
                RequirementCommand::Create { command } => {
                    let (qname, hash) = match command {
                        RequirementCreateCommand::User { name, display_name } => {
                            repo.create_requirement_user(&name, &display_name)?
                        }
                        RequirementCreateCommand::Story { name } => {
                            repo.create_requirement_story(&name)?
                        }
                        RequirementCreateCommand::System { name } => {
                            repo.create_requirement_system(&name)?
                        }
                        RequirementCreateCommand::Module { parent, name } => {
                            repo.create_requirement_module(&parent, &name)?
                        }
                        RequirementCreateCommand::Function { parent, name } => {
                            repo.create_requirement_function(&parent, &name)?
                        }
                    };
                    println!("{}", repo.resolve(qname)?);
                    println!("object {}", hash.to_hex());
                }
                RequirementCommand::List { kind } => {
                    for (_, object) in repo.list_objects()? {
                        let object_kind = object.kind().name();
                        if !object_kind.starts_with("Requirement") {
                            continue;
                        }
                        if let Some(kind) = &kind {
                            let expected = match kind.as_str() {
                                "user" => "RequirementUser",
                                "story" => "RequirementStory",
                                "system" => "RequirementSystem",
                                "module" => "RequirementModule",
                                "function" => "RequirementFunction",
                                other => bail!("unknown requirement kind {other}"),
                            };
                            if object_kind != expected {
                                continue;
                            }
                        }
                        println!("{}\t{}", object_kind, repo.resolve(object.qname())?);
                    }
                }
            }
        }
        Command::Show {
            qname,
            format,
            recursive,
            with_qname,
            reference,
        } => {
            let repo = Repository::open(".")?;
            let snapshot = match reference.as_deref() {
                Some(reference) => {
                    let commit = resolve_commit_ref(&repo, reference)?;
                    Some(Snapshot::from_entries(repo.read_commit(commit)?.objects))
                }
                None => None,
            };
            if recursive {
                if format != "md" {
                    bail!("--recursive requires --format md");
                }
                show_markdown_tree_in(&repo, snapshot.as_ref(), &qname, with_qname)?;
            } else {
                let (hash, object) = match snapshot.as_ref() {
                    Some(snapshot) => {
                        let hash = snapshot.get(SymbolHash::of(&qname)).with_context(|| {
                            format!(
                                "{qname} not found in {}",
                                reference.as_deref().unwrap_or("")
                            )
                        })?;
                        (hash, repo.read(hash)?)
                    }
                    None => repo.show_qname(&qname)?,
                };
                match format.as_str() {
                    "text" => show_object(&repo, hash, &object)?,
                    "json" => show_json(&repo, hash, &object)?,
                    "md" => show_markdown(&repo, hash, &object, with_qname)?,
                    other => bail!("unknown show format {other}"),
                }
            }
        }
        Command::Upload {
            qname,
            field,
            file,
            title,
        } => {
            let repo = Repository::open(".")?;
            let data =
                std::fs::read(&file).with_context(|| format!("read image {}", file.display()))?;
            if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
                bail!("{} is not a PNG file", file.display());
            }
            if repo.document_field_kind(&qname, &field)? == DocFieldKind::TopicList {
                let title = title.as_deref().unwrap_or("图像");
                let (topic, image) =
                    repo.doc_topic_image_add(&qname, &field, title, "image/png", data)?;
                println!("{topic}");
                println!("{image}");
            } else if let Some(title) = title.as_deref() {
                let (topic, _) = repo.doc_topic_add(&qname, &field, title)?;
                let topic = repo.resolve(topic)?;
                let (image, _) = repo.doc_image_add(&topic, "body", "image/png", data)?;
                println!("{topic}");
                println!("{}", repo.resolve(image)?);
            } else {
                let (image, _) = repo.doc_image_add(&qname, &field, "image/png", data)?;
                println!("{}", repo.resolve(image)?);
            }
        }
        Command::Download { qname, file } => {
            let repo = Repository::open(".")?;
            let (_, object) = repo.show_qname(&qname)?;
            let Object::DocumentImage(image) = object else {
                bail!("{qname} is not a DocumentImage");
            };
            std::fs::write(&file, image.data())
                .with_context(|| format!("write image {}", file.display()))?;
        }
        Command::Ls => {
            let repo = Repository::open(".")?;
            let mut rows = Vec::new();
            for (_, object) in repo.list_objects()? {
                let qname = repo.resolve(object.qname())?;
                rows.push((qname, object_kind_label(&object)));
            }
            rows.sort();
            for (qname, kind) in rows {
                println!("{kind}\t{qname}");
            }
        }
        Command::Search {
            query,
            kind,
            has_design,
            text,
        } => {
            let repo = Repository::open(".")?;
            // `--text` is one more filter, not a mode: applied on its own it used to replace
            // the query, the kinds and `--has-design`, so the other flags on the command line
            // had no effect.
            for (_, object) in repo.search(query.as_deref(), &kind, has_design, text.as_deref())? {
                println!(
                    "{}\t{}",
                    object_kind_label(&object),
                    repo.resolve(object.qname())?
                );
            }
        }
        Command::Check {
            space,
            require_ui_mockups,
        } => {
            let repo = Repository::open(".")?;
            // Other Arche repositories do not have field checkers yet. `check`
            // therefore reports only the diagnostics it can currently produce.
            //
            // `--require-ui-mockups` is a judgement about the interaction space, so it is
            // either the space the caller asked for, or it widens the default check to that
            // space. Accepting it where nobody can judge it (a requirement check, where it
            // used to be ignored) would report a pass for a rule that was never applied.
            let errors = match (space, require_ui_mockups) {
                (Some(CheckSpace::Requirement), true) => bail!(
                    "--require-ui-mockups asks about the interaction space: run \
                     `arche check interaction --require-ui-mockups`"
                ),
                (Some(CheckSpace::Requirement), false) => repo.check_requirement_space()?,
                (Some(CheckSpace::Interaction), require) => {
                    repo.check_interaction_space_with_ui(require)?
                }
                (None, false) => repo.check_requirement_space()?,
                (None, true) => {
                    let mut errors = repo.check_requirement_space()?;
                    errors.extend(repo.check_interaction_space_with_ui(true)?);
                    errors
                }
            };
            let found = errors.len();
            for error in errors {
                println!("{error}");
            }
            // The exit status is what a script or an agent that is told to run `arche check`
            // and stop on failure reads: printing the problems and answering zero says the
            // repository is fine. (Readers that look at the output instead of the status -
            // `CheckSpec { empty_output: true }` in Foundry - still see the same lines.)
            if found > 0 {
                bail!("{found} problems found");
            }
        }
        Command::Add {
            all,
            file,
            directory,
            qnames,
        } => {
            let repo = Repository::open(".")?;
            if let Some(file) = file {
                repo.add_file(&file)?;
            } else if let Some(directory) = directory {
                repo.add_directory(&directory)?;
            } else if all || qnames.is_empty() {
                repo.add_all()?;
            } else {
                repo.add(&qnames)?;
            }
        }
        Command::Unstage {
            file,
            directory,
            qnames,
        } => {
            let repo = Repository::open(".")?;
            if let Some(file) = file {
                repo.unstage_file(&file)?;
            } else if let Some(directory) = directory {
                repo.unstage_directory(&directory)?;
            } else {
                repo.unstage(&qnames)?;
            }
        }
        Command::Status { porcelain, detail } => {
            let repo = Repository::open(".")?;
            status(&repo, porcelain, detail)?;
        }
        Command::Diff { staged, reference } => {
            let repo = Repository::open(".")?;
            diff(&repo, staged, reference.as_deref())?;
        }
        Command::Commit {
            message,
            allow_empty,
            author,
        } => {
            let repo = Repository::open(".")?;
            let hash = repo.commit_index_as(&message, allow_empty, &author)?;
            println!("{}", hash.to_hex());
        }
        Command::Reset { hard, qnames } => {
            let repo = Repository::open(".")?;
            if qnames.is_empty() {
                repo.reset(hard)?;
            } else {
                // `--hard` with qnames restores those paths in the worktree as well; it used
                // to be accepted and ignored, leaving the caller with a "reset" worktree that
                // still had the changes.
                repo.reset_paths(&qnames, hard)?;
            }
        }
        Command::Batch { json } => {
            let repo = Repository::open(".")?;
            batch(&repo, &json)?;
        }
        Command::Rm {
            qnames,
            force,
            recursive,
        } => {
            let repo = Repository::open(".")?;
            repo.remove_objects(&qnames, force, recursive)?;
        }
        Command::Gc => {
            let repo = Repository::open(".")?;
            let removed = repo.gc()?;
            println!(
                "removed {} unreachable objects, {} symbols, {} commits",
                removed.objects, removed.symbols, removed.commits
            );
        }
        Command::Repack { legacy } => {
            let repo = Repository::open(".")?;
            let count = if legacy {
                repo.repack_legacy()?
            } else {
                repo.repack()?
            };
            println!("packed {count} records");
        }
        Command::Log { limit } => {
            let repo = Repository::open(".")?;
            for (hash, commit) in repo.log(Some(limit))? {
                println!("commit {}", hash.to_hex());
                println!("Author: {}", commit.author);
                println!("Date:   {}", commit.timestamp);
                println!();
                for line in commit.message.lines() {
                    println!("    {line}");
                }
                println!();
            }
        }
    }
    Ok(())
}

fn object_kind_label(object: &Object) -> String {
    match object {
        Object::InteractionElement(value) => format!("interaction-{}", value.kind_str()),
        _ => object.kind().name().to_owned(),
    }
}

fn show_object(repo: &Repository, hash: arche_core::ObjectHash, object: &Object) -> Result<()> {
    println!("qname: {}", repo.resolve(object.qname())?);
    let name = object.name();
    if !name.is_zero() {
        println!("name:  {}", repo.resolve(name)?);
    }
    println!("kind:  {}", object_kind_label(object));
    println!("hash:  {}", hash.to_hex());

    match object {
        Object::TechnicalRoot(value) => {
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("directory: {}", optional_symbol(repo, value.directory())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("system: {}", optional_symbol(repo, value.system())?);
        }
        Object::RequirementRoot(value) => {
            println!("user: {}", optional_symbol(repo, value.user())?);
            println!("story: {}", optional_symbol(repo, value.story())?);
            println!("system: {}", optional_symbol(repo, value.system())?);
        }
        Object::TechnicalSystem(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("members: {}", optional_symbol(repo, value.members())?);
            println!("modules: {}", optional_symbol(repo, value.modules())?);
            println!("layers: {}", optional_symbol(repo, value.layers())?);
            println!("constants: {}", optional_symbol(repo, value.constants())?);
            println!("variables: {}", optional_symbol(repo, value.variables())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "responsibilities",
                        arche_core::repo::DocFieldValue::Texts(value.responsibilities().to_vec()),
                    ),
                    (
                        "non_responsibilities",
                        arche_core::repo::DocFieldValue::Texts(
                            value.non_responsibilities().to_vec(),
                        ),
                    ),
                    (
                        "features",
                        arche_core::repo::DocFieldValue::Texts(value.features().to_vec()),
                    ),
                    (
                        "non_features",
                        arche_core::repo::DocFieldValue::Texts(value.non_features().to_vec()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                    (
                        "constraints",
                        arche_core::repo::DocFieldValue::Texts(value.constraints().to_vec()),
                    ),
                    (
                        "design_principles",
                        arche_core::repo::DocFieldValue::Texts(value.design_principles().to_vec()),
                    ),
                    (
                        "external_dependencies",
                        arche_core::repo::DocFieldValue::Texts(
                            value.external_dependencies().to_vec(),
                        ),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalModule(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("members: {}", optional_symbol(repo, value.members())?);
            print_symbol_list(repo, "dependencies", value.dependencies())?;
            println!("constants: {}", optional_symbol(repo, value.constants())?);
            println!("variables: {}", optional_symbol(repo, value.variables())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "responsibilities",
                        arche_core::repo::DocFieldValue::Texts(value.responsibilities().to_vec()),
                    ),
                    (
                        "non_responsibilities",
                        arche_core::repo::DocFieldValue::Texts(
                            value.non_responsibilities().to_vec(),
                        ),
                    ),
                    (
                        "features",
                        arche_core::repo::DocFieldValue::Texts(value.features().to_vec()),
                    ),
                    (
                        "non_features",
                        arche_core::repo::DocFieldValue::Texts(value.non_features().to_vec()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                    (
                        "constraints",
                        arche_core::repo::DocFieldValue::Texts(value.constraints().to_vec()),
                    ),
                    (
                        "design_principles",
                        arche_core::repo::DocFieldValue::Texts(value.design_principles().to_vec()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalDirectory(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("children: {}", optional_symbol(repo, value.children())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalFile(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("entities: {}", optional_symbol(repo, value.entities())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalLayer(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("members: {}", optional_symbol(repo, value.members())?);
            print_symbol_list(repo, "dependencies", value.dependencies())?;
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalNamespace(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("children: {}", optional_symbol(repo, value.children())?);
            println!("entities: {}", optional_symbol(repo, value.entities())?);
            println!("constants: {}", optional_symbol(repo, value.constants())?);
            println!("variables: {}", optional_symbol(repo, value.variables())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalClass(value) => {
            println!("parent: {}", optional_symbol(repo, value.parent())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("superclass: {}", optional_symbol(repo, value.superclass())?);
            print_symbol_list(repo, "interfaces", value.interfaces())?;
            print_symbol_list(repo, "mixins", value.mixins())?;
            print_symbol_list(repo, "explicit_dependencies", value.explicit_dependencies())?;
            print_symbol_list(repo, "implicit_dependencies", value.implicit_dependencies())?;
            println!("method: {}", optional_symbol(repo, value.method())?);
            println!("types: {}", optional_symbol(repo, value.types())?);
            println!("parts: {}", optional_symbol(repo, value.parts())?);
            println!("constants: {}", optional_symbol(repo, value.constants())?);
            println!("members: {}", optional_symbol(repo, value.members())?);
            println!("properties: {}", optional_symbol(repo, value.properties())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "responsibilities",
                        arche_core::repo::DocFieldValue::Texts(value.responsibilities().to_vec()),
                    ),
                    (
                        "non_responsibilities",
                        arche_core::repo::DocFieldValue::Texts(
                            value.non_responsibilities().to_vec(),
                        ),
                    ),
                    (
                        "features",
                        arche_core::repo::DocFieldValue::Texts(value.features().to_vec()),
                    ),
                    (
                        "non_features",
                        arche_core::repo::DocFieldValue::Texts(value.non_features().to_vec()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                    (
                        "constraints",
                        arche_core::repo::DocFieldValue::Texts(value.constraints().to_vec()),
                    ),
                    (
                        "design_principles",
                        arche_core::repo::DocFieldValue::Texts(value.design_principles().to_vec()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalStruct(value) => {
            println!("parent: {}", optional_symbol(repo, value.parent())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            print_symbol_list(repo, "dependencies", value.dependencies())?;
            println!("method: {}", optional_symbol(repo, value.method())?);
            println!("types: {}", optional_symbol(repo, value.types())?);
            println!("constants: {}", optional_symbol(repo, value.constants())?);
            println!("members: {}", optional_symbol(repo, value.members())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                ],
            )?;
        }
        Object::TechnicalEnum(value) => {
            println!("parent: {}", optional_symbol(repo, value.parent())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            print_symbol_list(repo, "dependencies", value.dependencies())?;
            println!("values: {}", optional_symbol(repo, value.values())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalInterface(value) => {
            println!("parent: {}", optional_symbol(repo, value.parent())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("extends: {}", optional_symbol(repo, value.extends())?);
            print_symbol_list(repo, "dependencies", value.dependencies())?;
            println!("methods: {}", optional_symbol(repo, value.methods())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "responsibilities",
                        arche_core::repo::DocFieldValue::Texts(value.responsibilities().to_vec()),
                    ),
                    (
                        "non_responsibilities",
                        arche_core::repo::DocFieldValue::Texts(
                            value.non_responsibilities().to_vec(),
                        ),
                    ),
                    (
                        "features",
                        arche_core::repo::DocFieldValue::Texts(value.features().to_vec()),
                    ),
                    (
                        "non_features",
                        arche_core::repo::DocFieldValue::Texts(value.non_features().to_vec()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalMethod(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("is_static: {}", value.is_static());
            println!("is_async: {}", value.is_async());
            println!("is_abstract: {}", value.is_abstract());
            println!("is_const: {}", value.is_const());
            println!("overrides: {}", optional_symbol(repo, value.overrides())?);
            print_symbol_list(repo, "explicit_dependencies", value.explicit_dependencies())?;
            print_symbol_list(repo, "implicit_dependencies", value.implicit_dependencies())?;
            println!("arguments: {}", optional_symbol(repo, value.arguments())?);
            println!(
                "return_value: {}",
                optional_symbol(repo, value.return_value())?
            );
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalFunction(value) => {
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("is_async: {}", value.is_async());
            print_symbol_list(repo, "explicit_dependencies", value.explicit_dependencies())?;
            print_symbol_list(repo, "implicit_dependencies", value.implicit_dependencies())?;
            println!("arguments: {}", optional_symbol(repo, value.arguments())?);
            println!(
                "return_value: {}",
                optional_symbol(repo, value.return_value())?
            );
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalMixin(value) => {
            println!("parent: {}", optional_symbol(repo, value.parent())?);
            println!("namespace: {}", optional_symbol(repo, value.namespace())?);
            println!("file: {}", optional_symbol(repo, value.file())?);
            println!("module: {}", optional_symbol(repo, value.module())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            print_symbol_list(repo, "on", value.on())?;
            println!("superclass: {}", optional_symbol(repo, value.superclass())?);
            print_symbol_list(repo, "interfaces", value.interfaces())?;
            print_symbol_list(repo, "mixins", value.mixins())?;
            print_symbol_list(repo, "explicit_dependencies", value.explicit_dependencies())?;
            print_symbol_list(repo, "implicit_dependencies", value.implicit_dependencies())?;
            println!("methods: {}", optional_symbol(repo, value.methods())?);
            println!("types: {}", optional_symbol(repo, value.types())?);
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "responsibilities",
                        arche_core::repo::DocFieldValue::Texts(value.responsibilities().to_vec()),
                    ),
                    (
                        "non_responsibilities",
                        arche_core::repo::DocFieldValue::Texts(
                            value.non_responsibilities().to_vec(),
                        ),
                    ),
                    (
                        "features",
                        arche_core::repo::DocFieldValue::Texts(value.features().to_vec()),
                    ),
                    (
                        "non_features",
                        arche_core::repo::DocFieldValue::Texts(value.non_features().to_vec()),
                    ),
                    (
                        "invariants",
                        arche_core::repo::DocFieldValue::Texts(value.invariants().to_vec()),
                    ),
                    (
                        "usage",
                        arche_core::repo::DocFieldValue::Topics(value.usage().clone()),
                    ),
                    (
                        "design_points",
                        arche_core::repo::DocFieldValue::Topics(value.design_points().clone()),
                    ),
                ],
            )?;
        }
        Object::TechnicalPart(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            print_symbol_list(repo, "explicit_dependencies", value.explicit_dependencies())?;
            print_symbol_list(repo, "implicit_dependencies", value.implicit_dependencies())?;
            println!("members: {}", optional_symbol(repo, value.members())?);
            println!("methods: {}", optional_symbol(repo, value.methods())?);
            println!("types: {}", optional_symbol(repo, value.types())?);
        }
        Object::RequirementUser(value) => {
            println!("display_name: {}", value.display_name());
            println!("age: {}", value.age());
            println!("occupation: {}", value.occupation());
            print_design_fields(
                repo,
                &[
                    (
                        "situations",
                        arche_core::repo::DocFieldValue::Texts(value.situations().to_vec()),
                    ),
                    (
                        "hobbies",
                        arche_core::repo::DocFieldValue::Texts(value.hobbies().to_vec()),
                    ),
                    (
                        "needs",
                        arche_core::repo::DocFieldValue::Texts(value.needs().to_vec()),
                    ),
                ],
            )?;
            println!("priority: {}", priority_display(value.priority()));
            print_symbol_list(repo, "stories", value.stories())?;
        }
        Object::RequirementStory(value) => {
            println!("display_name: {}", value.display_name());
            println!(
                "protagonist: {}",
                optional_symbol(repo, value.protagonist())?
            );
            print_symbol_list(repo, "supporters", value.supporters())?;
            print_design_fields(
                repo,
                &[(
                    "preconditions",
                    arche_core::repo::DocFieldValue::Texts(value.preconditions().to_vec()),
                )],
            )?;
            println!("frequency: {}", frequency_display(value.frequency()));
            print_design_fields(
                repo,
                &[(
                    "narrative",
                    arche_core::repo::DocFieldValue::Ref(value.narrative().get()),
                )],
            )?;
            print_symbol_list(repo, "functions", value.functions())?;
            print_design_fields(
                repo,
                &[(
                    "requirement",
                    arche_core::repo::DocFieldValue::Texts(value.requirement().to_vec()),
                )],
            )?;
        }
        Object::RequirementSystem(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("display_name: {}", value.display_name());
            print_symbol_list(repo, "users", value.users())?;
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "app_form",
                        arche_core::repo::DocFieldValue::Ref(value.app_form().get()),
                    ),
                ],
            )?;
            println!("modules: {}", optional_symbol(repo, value.modules())?);
        }
        Object::RequirementModule(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("display_name: {}", value.display_name());
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
            println!("functions: {}", optional_symbol(repo, value.functions())?);
        }
        Object::RequirementFunction(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("display_name: {}", value.display_name());
            println!("type: {}", function_type_display(value.function_type()));
            print_design_fields(
                repo,
                &[
                    (
                        "position",
                        arche_core::repo::DocFieldValue::Ref(value.position().get()),
                    ),
                    (
                        "preconditions",
                        arche_core::repo::DocFieldValue::Texts(value.preconditions().to_vec()),
                    ),
                    (
                        "inputs",
                        arche_core::repo::DocFieldValue::Texts(value.inputs().to_vec()),
                    ),
                    (
                        "outputs",
                        arche_core::repo::DocFieldValue::Texts(value.outputs().to_vec()),
                    ),
                    (
                        "effects",
                        arche_core::repo::DocFieldValue::Texts(value.effects().to_vec()),
                    ),
                ],
            )?;
        }
        Object::ObjectList(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("items: {}", value.items().len());
            for item in value.items() {
                println!("  - {}", repo.resolve(repo.read(*item)?.qname())?);
            }
        }
        Object::Root(value) => {
            println!("source_commit: {}", value.source_commit());
            println!("technical: {}", value.technical().get().to_hex());
            println!("requirement: {}", value.requirement().get().to_hex());
            println!("concept: {}", value.concept().get().to_hex());
            // The interaction root is required by `commit_index_as` (`missing interaction root`)
            // and is cleared by `arche rm interaction --force`; without this line the text
            // projection looked exactly the same when it was zero, and only `arche commit`
            // reported the loss.
            println!("interaction: {}", value.interaction().get().to_hex());
        }
        Object::Concept(value) => {
            println!("display_name: {}", value.display_name());
            print_design_fields(
                repo,
                &[(
                    "explanation",
                    arche_core::repo::DocFieldValue::Paragraphs(value.explanation().clone()),
                )],
            )?;
        }
        Object::DocumentText(value) => {
            println!("text: {}", value.content());
        }
        Object::DocumentImage(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("media_type: {}", value.media_type());
            println!("size: {}", value.data().len());
        }
        Object::DocumentTopic(value) => {
            println!("title: {}", value.title());
            println!("body: {}", value.body().get().to_hex());
        }
        Object::DocumentList(value) => {
            println!("items: {}", value.items().len());
        }
        Object::DocumentParagraphList(value) => {
            println!("items: {}", value.items().len());
        }
        Object::TechnicalVariable(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalConstant(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalMember(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            println!("is_static: {}", value.is_static());
            println!("is_const: {}", value.is_const());
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalProperty(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            println!("getter: {}", optional_symbol(repo, value.getter())?);
            println!("setter: {}", optional_symbol(repo, value.setter())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalEnumValue(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalArgument(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::TechnicalReturnValue(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("source: {}", optional_symbol(repo, value.source())?);
            println!("ty: {}", optional_symbol(repo, value.ty())?);
            print_design_fields(
                repo,
                &[(
                    "position",
                    arche_core::repo::DocFieldValue::Ref(value.position().get()),
                )],
            )?;
        }
        Object::ProjectRoot(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("document: {}", optional_symbol(repo, value.document())?);
        }
        Object::ProjectDocument(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            print_design_fields(
                repo,
                &[(
                    "document",
                    arche_core::repo::DocFieldValue::Ref(value.document().get()),
                )],
            )?;
        }
        Object::InteractionRoot(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("system: {}", optional_symbol(repo, value.system())?);
            println!("flow: {}", optional_symbol(repo, value.flow())?);
        }
        Object::InteractionSystemRoot(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            print_object_list(repo, "systems", value.systems())?;
        }
        Object::InteractionFlowRoot(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            print_object_list(repo, "directories", value.directories())?;
            print_object_list(repo, "flows", value.flows())?;
        }
        Object::InteractionFlowDirectory(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            print_object_list(repo, "directories", value.directories())?;
            print_object_list(repo, "flows", value.flows())?;
        }
        Object::InteractionSystem(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!(
                "requirement_system: {}",
                repo.resolve(value.requirement_system())?
            );
            println!("medium: {}", value.medium());
            print_object_list(repo, "top_level", value.top_level())?;
            println!("entry: {}", optional_symbol(repo, value.entry())?);
        }
        Object::InteractionElement(value) => {
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("display_name: {}", value.display_name());
            println!("position: {}", value.position());
            print_strings("notes", value.notes());
            print_object_list(repo, "children", value.children())?;
            for (index, topic) in value.ui_mockups().items().iter().enumerate() {
                let image = topic
                    .image()
                    .and_then(|image| repo.read(image).ok())
                    .and_then(|object| repo.resolve(object.qname()).ok())
                    .unwrap_or_default();
                println!("ui_mockups[{index}]: {} ({image})", topic.title());
            }
            println!("properties: {}", value.properties_json());
        }
        Object::InteractionFlow(value) => {
            if let Some(display_name) = repo.interaction_flow_display_name(value)? {
                println!("display_name: {display_name}");
            }
            println!("parent: {}", repo.resolve(value.parent())?);
            println!("function: {}", repo.resolve(value.function())?);
            print_object_list(repo, "elements", value.elements())?;
            println!("description: {}", value.description());
        }
        _ => {}
    }
    Ok(())
}

fn show_json(repo: &Repository, hash: ObjectHash, object: &Object) -> Result<()> {
    let qname = repo.resolve(object.qname())?;
    print!(
        "{{\"qname\":\"{}\",\"kind\":\"{}\",\"hash\":\"{}\"",
        json_escape(&qname),
        object_kind_label(object),
        hash.to_hex()
    );
    let name = object.name();
    if !name.is_zero() {
        print!(",\"name\":\"{}\"", json_escape(&repo.resolve(name)?));
    }
    if let Object::InteractionFlow(flow) = object
        && let Some(display_name) = repo.interaction_flow_display_name(flow)?
    {
        print!(",\"display_name\":\"{}\"", json_escape(&display_name));
    }
    let fields = arche_core::repo::doc_fields(object);
    let present = fields
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect::<Vec<_>>();
    print!(",\"fields\":{{");
    for (index, (field, value)) in present.iter().enumerate() {
        if index > 0 {
            print!(",");
        }
        print!(
            "\"{}\":{}",
            json_escape(field),
            doc_field_json(repo, value)?
        );
    }
    print!("}}");
    let attributes = repo.object_attributes(object)?;
    if !attributes.is_empty() {
        print!(",\"attributes\":{{");
        for (index, (name, value)) in attributes.iter().enumerate() {
            if index > 0 {
                print!(",");
            }
            let value = match name.as_str() {
                "priority" => value
                    .parse::<u8>()
                    .ok()
                    .and_then(priority_slug)
                    .unwrap_or(value.as_str()),
                "type" => value
                    .parse::<u8>()
                    .ok()
                    .and_then(function_type_slug)
                    .unwrap_or(value.as_str()),
                "frequency" => value
                    .parse::<u8>()
                    .ok()
                    .and_then(frequency_slug)
                    .unwrap_or(value.as_str()),
                _ => value.as_str(),
            };
            print!("\"{}\":\"{}\"", json_escape(name), json_escape(value));
        }
        print!("}}");
    }
    println!("}}");
    Ok(())
}

fn json_block(repo: &Repository, object: &Object) -> Result<String> {
    Ok(match object {
        Object::DocumentText(value) => format!(
            "{{\"type\":\"DocumentText\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}",
            json_escape(value.content())
        ),
        Object::DocumentList(value) => {
            let items = value
                .items()
                .iter()
                .map(|hash| {
                    let item = repo.read(*hash)?;
                    match item {
                        Object::DocumentText(text) => Ok(format!(
                            "{{\"type\":\"text\",\"text\":\"{}\"}}",
                            json_escape(text.content())
                        )),
                        other => Ok(format!(
                            "{{\"type\":\"object\",\"qname\":\"{}\"}}",
                            json_escape(&repo.resolve(other.qname())?)
                        )),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            format!(
                "{{\"type\":\"DocumentList\",\"items\":[{}]}}",
                items.join(",")
            )
        }
        Object::DocumentParagraphList(value) => {
            let items = value
                .items()
                .iter()
                .map(|hash| json_block(repo, &repo.read(*hash)?))
                .collect::<Result<Vec<_>>>()?;
            format!(
                "{{\"type\":\"DocumentParagraphList\",\"items\":[{}]}}",
                items.join(",")
            )
        }
        Object::DocumentTopic(value) => {
            let body = repo.read(value.body().get())?;
            format!(
                "{{\"type\":\"topic\",\"title\":\"{}\",\"body\":{}}}",
                json_escape(value.title()),
                json_block(repo, &body)?
            )
        }
        Object::DocumentCode(value) => format!(
            "{{\"type\":\"code\",\"language\":\"{}\",\"source\":\"{}\"}}",
            json_escape(value.language()),
            json_escape(value.source())
        ),
        Object::DocumentMermaid(value) => format!(
            "{{\"type\":\"mermaid\",\"source\":\"{}\"}}",
            json_escape(value.source())
        ),
        Object::DocumentHtml(value) => format!(
            "{{\"type\":\"html\",\"source\":\"{}\"}}",
            json_escape(value.source())
        ),
        Object::DocumentImage(value) => format!(
            "{{\"type\":\"image\",\"qname\":\"{}\",\"media_type\":\"{}\",\"size\":{}}}",
            json_escape(&repo.resolve(value.qname())?),
            json_escape(value.media_type()),
            value.data().len()
        ),
        other => format!(
            "{{\"type\":\"{}\",\"qname\":\"{}\"}}",
            object_kind_label(other),
            json_escape(&repo.resolve(other.qname())?)
        ),
    })
}

fn doc_field_json(repo: &Repository, value: &arche_core::repo::DocFieldValue) -> Result<String> {
    use arche_core::repo::DocFieldValue;
    Ok(match value {
        DocFieldValue::Ref(hash) => json_block(repo, &repo.read(*hash)?)?,
        DocFieldValue::Texts(values) => {
            let items = values
                .iter()
                .map(|text| format!("{{\"type\":\"text\",\"text\":\"{}\"}}", json_escape(text)))
                .collect::<Vec<_>>();
            format!(
                "{{\"type\":\"DocumentList\",\"items\":[{}]}}",
                items.join(",")
            )
        }
        DocFieldValue::Paragraphs(value) => paragraphs_json(value.items()),
        DocFieldValue::Topics(value) => {
            let items = value
                .items()
                .iter()
                .map(|topic| {
                    let mut body = topic
                        .body()
                        .items()
                        .iter()
                        .map(|text| {
                            format!(
                                "{{\"type\":\"DocumentText\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}",
                                json_escape(text)
                            )
                        })
                        .collect::<Vec<_>>();
                    if let Some(image) = topic.image() {
                        let image = repo.read(image)?;
                        body.push(format!(
                            "{{\"type\":\"image\",\"qname\":\"{}\",\"media_type\":\"{}\",\"size\":{}}}",
                            json_escape(&repo.resolve(image.qname())?),
                            json_escape(match &image {
                                Object::DocumentImage(value) => value.media_type(),
                                _ => "",
                            }),
                            match &image {
                                Object::DocumentImage(value) => value.data().len(),
                                _ => 0,
                            }
                        ));
                    }
                    Ok(format!(
                        "{{\"type\":\"topic\",\"title\":\"{}\",\"body\":{{\"type\":\"DocumentParagraphList\",\"items\":[{}]}}}}",
                        json_escape(topic.title()),
                        body.join(",")
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            format!(
                "{{\"type\":\"DocumentParagraphList\",\"items\":[{}]}}",
                items.join(",")
            )
        }
    })
}

fn paragraphs_json(items: &[String]) -> String {
    let items = items
        .iter()
        .map(|text| {
            format!(
                "{{\"type\":\"DocumentText\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}",
                json_escape(text)
            )
        })
        .collect::<Vec<_>>();
    format!(
        "{{\"type\":\"DocumentParagraphList\",\"items\":[{}]}}",
        items.join(",")
    )
}

fn show_markdown(
    repo: &Repository,
    hash: ObjectHash,
    object: &Object,
    with_qname: bool,
) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    print_markdown_object(&mut out, repo, hash, object, with_qname, 1)?;
    out.flush()?;
    Ok(())
}

fn resolve_commit_ref(repo: &Repository, reference: &str) -> Result<CommitHash> {
    if reference == "HEAD" {
        return repo.head_commit();
    }
    if let Ok(hash) = CommitHash::from_hex(reference) {
        return Ok(hash);
    }
    let candidates = [
        reference.to_owned(),
        format!("refs/heads/{reference}"),
        format!("refs/remotes/{reference}"),
        format!("refs/remotes/origin/{reference}"),
    ];
    for name in candidates {
        if let Some(hash) = repo.ref_hash(&name)? {
            return Ok(hash);
        }
    }
    bail!("unknown ref {reference}")
}

fn show_markdown_tree_in(
    repo: &Repository,
    snapshot: Option<&Snapshot>,
    qname: &str,
    with_qname: bool,
) -> Result<()> {
    let (root_hash, root_object) = match snapshot {
        Some(snapshot) => {
            let hash = snapshot
                .get(SymbolHash::of(qname))
                .with_context(|| format!("{qname} not found in ref"))?;
            (hash, repo.read(hash)?)
        }
        None => repo.show_qname(qname)?,
    };
    let prefix = format!("{qname}/");
    // Narrow by qname before decoding anything. A symbol record is a small
    // read; decoding every object in the repository (documents, images) to
    // then throw away everything outside the prefix costs the whole tree, and
    // `arche show <system> --recursive` used to cost exactly the same as
    // `arche show technical --recursive`. So the symbols are resolved first and
    // only the objects under the prefix are read.
    let entries: Vec<(SymbolHash, ObjectHash)> = match snapshot {
        Some(snapshot) => snapshot
            .entries()
            .iter()
            .map(|(symbol, hash)| (*symbol, *hash))
            .collect(),
        None => repo
            .worktree_snapshot()?
            .entries()
            .iter()
            .map(|(symbol, hash)| (*symbol, *hash))
            .collect(),
    };
    let mut rows = vec![(qname.to_owned(), root_hash, root_object)];
    for (symbol, hash) in entries {
        let object_qname = repo.resolve(symbol)?;
        if object_qname == qname || !object_qname.starts_with(&prefix) {
            continue;
        }
        let object = repo.read(hash)?;
        if is_document_part(&object) {
            continue;
        }
        rows.push((object_qname, hash, object));
    }
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for (_, hash, object) in rows {
        print_markdown_object(&mut out, repo, hash, &object, with_qname, 1)?;
    }
    out.flush()?;
    Ok(())
}

/// The objects that a document field points at rather than documents of their
/// own: they are printed through the field that holds them.
fn is_document_part(object: &Object) -> bool {
    matches!(
        object,
        Object::ObjectList(_)
            | Object::DocumentText(_)
            | Object::DocumentList(_)
            | Object::DocumentParagraphList(_)
            | Object::DocumentTopic(_)
            | Object::DocumentCode(_)
            | Object::DocumentMermaid(_)
            | Object::DocumentHtml(_)
            | Object::DocumentImage(_)
    )
}

fn print_markdown_object(
    out: &mut dyn std::io::Write,
    repo: &Repository,
    _hash: ObjectHash,
    object: &Object,
    with_qname: bool,
    level: usize,
) -> Result<()> {
    let qname = repo.resolve(object.qname())?;
    let name = object.name();
    let title = match object {
        Object::InteractionFlow(flow) => repo
            .interaction_flow_display_name(flow)?
            .unwrap_or_else(|| qname.clone()),
        _ if name.is_zero() => qname.clone(),
        _ => repo.resolve(name)?,
    };
    writeln!(out, "{} {title}\n", "#".repeat(level))?;
    writeln!(out, "- qname: `{qname}`")?;
    writeln!(out, "- kind: `{}`\n", object_kind_label(object))?;
    let attributes = repo.object_attributes(object)?;
    if !attributes.is_empty() {
        for (name, value) in attributes {
            let value = match (name.as_str(), object) {
                ("type", Object::RequirementFunction(function)) => {
                    function_type_display(function.function_type()).to_string()
                }
                ("frequency", Object::RequirementStory(story)) => {
                    frequency_display(story.frequency()).to_string()
                }
                ("priority", Object::RequirementUser(user)) => {
                    priority_display(user.priority()).to_string()
                }
                _ => value,
            };
            writeln!(out, "- {name}: {value}")?;
        }
        writeln!(out)?;
    }
    for (field, value) in arche_core::repo::doc_fields(object) {
        if value.is_empty() {
            continue;
        }
        print_doc_field_markdown(out, repo, field, &value, level + 1, with_qname)?;
    }
    Ok(())
}

fn print_doc_field_markdown(
    out: &mut dyn std::io::Write,
    repo: &Repository,
    field: &str,
    value: &arche_core::repo::DocFieldValue,
    level: usize,
    with_qname: bool,
) -> Result<()> {
    use arche_core::repo::DocFieldValue;
    match value {
        DocFieldValue::Ref(hash) => {
            let field_object = repo.read(*hash)?;
            if with_qname && !matches!(field_object, Object::DocumentText(_)) {
                writeln!(out, "（qname: `{}`）", repo.resolve(field_object.qname())?)?;
            }
            writeln!(out, "{} {field}\n", "#".repeat(level))?;
            print_markdown_block(out, repo, &field_object, level, with_qname)?;
        }
        DocFieldValue::Texts(values) => {
            writeln!(out, "{} {field}\n", "#".repeat(level))?;
            for value in values {
                writeln!(out, "- {value}")?;
            }
            writeln!(out)?;
        }
        DocFieldValue::Paragraphs(value) => {
            writeln!(out, "{} {field}\n", "#".repeat(level))?;
            for paragraph in value.items() {
                writeln!(out, "{paragraph}\n")?;
            }
        }
        DocFieldValue::Topics(value) => {
            writeln!(out, "{} {field}\n", "#".repeat(level))?;
            for topic in value.items() {
                writeln!(out, "{} {}\n", "#".repeat(level + 1), topic.title())?;
                for paragraph in topic.body().items() {
                    writeln!(out, "{paragraph}\n")?;
                }
                if let Some(image) = topic.image() {
                    let object = repo.read(image)?;
                    writeln!(out, "- image: {}", repo.resolve(object.qname())?)?;
                    writeln!(out, "![{}](arche://{})\n", topic.title(), image.to_hex())?;
                }
            }
        }
    }
    Ok(())
}

fn print_markdown_block(
    out: &mut dyn std::io::Write,
    repo: &Repository,
    object: &Object,
    level: usize,
    with_qname: bool,
) -> Result<()> {
    match object {
        Object::DocumentText(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(out, "{}\n", value.content())?;
        }
        Object::DocumentList(value) => {
            for hash in value.items().iter() {
                let item = repo.read(*hash)?;
                match &item {
                    Object::DocumentText(text) => {
                        if with_qname {
                            writeln!(
                                out,
                                "- （qname: `{}`） {}",
                                repo.resolve(item.qname())?,
                                text.content()
                            )?;
                        } else {
                            writeln!(out, "- {}", text.content())?;
                        }
                    }
                    other => {
                        if with_qname {
                            writeln!(out, "（qname: `{}`）", repo.resolve(item.qname())?)?;
                        }
                        writeln!(
                            out,
                            "- {}: `{}`",
                            object_kind_label(other),
                            repo.resolve(other.qname())?
                        )?;
                    }
                }
            }
            writeln!(out)?;
        }
        Object::DocumentParagraphList(value) => {
            for hash in value.items().iter() {
                print_markdown_block(out, repo, &repo.read(*hash)?, level + 1, with_qname)?;
            }
        }
        Object::DocumentTopic(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(out, "{} {}\n", "#".repeat(level), value.title())?;
            print_markdown_block(
                out,
                repo,
                &repo.read(value.body().get())?,
                level + 1,
                with_qname,
            )?;
        }
        Object::DocumentCode(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(out, "```{}\n{}\n```\n", value.language(), value.source())?;
        }
        Object::DocumentMermaid(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(out, "```mermaid\n{}\n```\n", value.source())?;
        }
        Object::DocumentHtml(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(out, "```html\n{}\n```\n", value.source())?;
        }
        Object::DocumentImage(value) => {
            writeln!(
                out,
                "- image: `{}` ({}, {} bytes)\n",
                repo.resolve(object.qname())?,
                value.media_type(),
                value.data().len()
            )?;
        }
        Object::InteractionElement(value) => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(object.qname())?)?;
            }
            writeln!(
                out,
                "{} {}\n",
                "#".repeat(level),
                repo.resolve(value.name())?
            )?;
            writeln!(out, "- kind: `interaction-{}`", value.kind_str())?;
            if !value.display_name().is_empty() {
                writeln!(out, "- display_name: {}", value.display_name())?;
            }
            writeln!(out, "- position: {}", value.position())?;
            for note in value.notes() {
                writeln!(out, "- note: {note}")?;
            }
            if !value.ui_mockups().is_empty() {
                writeln!(out)?;
                print_doc_field_markdown(
                    out,
                    repo,
                    "ui_mockups",
                    &arche_core::repo::DocFieldValue::Topics(value.ui_mockups().clone()),
                    level + 1,
                    with_qname,
                )?;
            }
            writeln!(out)?;
        }
        other => {
            if with_qname {
                writeln!(out, "（qname: `{}`）", repo.resolve(other.qname())?)?;
            }
            writeln!(
                out,
                "- {}: `{}`\n",
                object_kind_label(other),
                repo.resolve(other.qname())?
            )?;
        }
    }
    Ok(())
}

fn json_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

fn status(repo: &Repository, porcelain: bool, detail: bool) -> Result<()> {
    let head = repo.head_snapshot()?;
    let index = repo.index_snapshot()?;
    let worktree = repo.worktree_snapshot()?;
    if porcelain {
        return status_porcelain(repo, &index, &worktree, detail);
    }
    println!("repository: {}", repo.root().display());
    println!("branch: {}", repo.current_branch()?);
    println!("HEAD: {}", repo.head_commit()?.to_hex());
    println!();
    println!("Changes to be committed:");
    print_snapshot_changes(repo, &head, &index)?;
    println!();
    println!("Changes not staged for commit:");
    print_snapshot_changes(repo, &index, &worktree)?;
    Ok(())
}

fn status_porcelain(
    repo: &Repository,
    index: &Snapshot,
    worktree: &Snapshot,
    detail: bool,
) -> Result<()> {
    for change in snapshot_changes(index, worktree) {
        let hash = change.new.or(change.old).expect("one side exists");
        if detail {
            let object = repo.read(hash)?;
            let source = object_source_path(repo, &object)?;
            println!(
                "{}\t{}\t{source}\t{}",
                change.status,
                object_kind_label(&object),
                repo.resolve(change.qname)?
            );
        } else {
            println!("{}\t{}", change.status, repo.resolve(change.qname)?);
        }
    }
    Ok(())
}

/// One object whose record differs between two snapshots.
struct SnapshotChange {
    qname: SymbolHash,
    status: char,
    old: Option<ObjectHash>,
    new: Option<ObjectHash>,
}

/// The objects that changed between two snapshots: `A` when the object only
/// exists in `new`, `D` when it only exists in `old`, `M` when both exist with
/// different hashes. `root` is the same in every snapshot and is not a change.
///
/// `arche status` (both formats) and `arche diff` answer different questions
/// about this one set - a letter per object, or a letter plus what the record
/// says - so the comparison lives here and each caller only decides how to
/// print it. Three copies used to answer it separately, and a change to one of
/// them (the root skip, the ordering, a new state) did not reach the others.
fn snapshot_changes(old: &Snapshot, new: &Snapshot) -> Vec<SnapshotChange> {
    let mut qnames = BTreeSet::new();
    qnames.extend(old.entries().iter().map(|(qname, _)| *qname));
    qnames.extend(new.entries().iter().map(|(qname, _)| *qname));
    let root = SymbolHash::of("root");
    let mut changes = Vec::new();
    for qname in qnames {
        if qname == root {
            continue;
        }
        let old_hash = old.get(qname);
        let new_hash = new.get(qname);
        if old_hash == new_hash {
            continue;
        }
        let status = match (old_hash, new_hash) {
            (None, Some(_)) => 'A',
            (Some(_), None) => 'D',
            _ => 'M',
        };
        changes.push(SnapshotChange {
            qname,
            status,
            old: old_hash,
            new: new_hash,
        });
    }
    changes.sort_by_key(|change| change.qname.to_hex());
    changes
}

fn object_source_path(repo: &Repository, object: &Object) -> Result<String> {
    let path = match object {
        Object::TechnicalDirectory(value) => value.source().path,
        Object::TechnicalFile(value) => value.source().path,
        Object::TechnicalClass(value) => value.source().path,
        Object::TechnicalStruct(value) => value.source().path,
        Object::TechnicalEnum(value) => value.source().path,
        Object::TechnicalInterface(value) => value.source().path,
        Object::TechnicalMethod(value) => value.source().path,
        Object::TechnicalFunction(value) => value.source().path,
        Object::TechnicalMixin(value) => value.source().path,
        Object::TechnicalPart(value) => value.source().path,
        Object::TechnicalVariable(value) => value.source().path,
        Object::TechnicalConstant(value) => value.source().path,
        Object::TechnicalMember(value) => value.source().path,
        Object::TechnicalEnumValue(value) => value.source().path,
        Object::TechnicalArgument(value) => value.source().path,
        Object::TechnicalReturnValue(value) => value.source().path,
        _ => return Ok(String::from("-")),
    };
    if path.is_zero() {
        Ok(String::from("-"))
    } else {
        repo.resolve(path)
    }
}

/// The text of a free-form argument: `-` reads it from stdin, anything else is
/// the text itself.
///
/// A comment body or a resolve conclusion comes from what the writer read -
/// source lines, issue text, other comments - so it can contain `'`. Passing it
/// as a shell-quoted argument breaks at the first quote and lets the rest of the
/// text be read as shell syntax. Reading it from stdin (`arche comment add <qname> -`
/// with a quoted heredoc) keeps the text out of the command line altogether.
fn read_text_argument(text: &str) -> Result<String> {
    if text != "-" {
        return Ok(text.to_owned());
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

#[allow(clippy::too_many_arguments)]
fn read_json_value(source: &str) -> Result<serde_json::Value> {
    let text = if source == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else if source.trim_start().starts_with('{') {
        source.to_owned()
    } else {
        std::fs::read_to_string(source).with_context(|| format!("read JSON file {source}"))?
    };
    serde_json::from_str(&text).context("parse JSON")
}

fn json_display_name(value: &serde_json::Value) -> Option<&str> {
    value
        .get("display_name")
        .and_then(|value| value.as_str())
        .or_else(|| {
            value
                .get("attributes")
                .and_then(|value| value.get("display_name"))
                .and_then(|value| value.as_str())
        })
}

fn json_function_type(value: &serde_json::Value) -> Option<&str> {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .or_else(|| {
            value
                .get("attributes")
                .and_then(|value| value.get("type"))
                .and_then(|value| value.as_str())
        })
}

fn json_document_value(kind: DocFieldKind, value: &serde_json::Value) -> Result<serde_json::Value> {
    if value.get("type").is_some() {
        return Ok(value.clone());
    }
    match kind {
        DocFieldKind::Text => {
            let text = value.as_str().context("text field requires a string")?;
            Ok(serde_json::json!({
                "type": "DocumentText",
                "content": [{"type": "text", "text": text}]
            }))
        }
        DocFieldKind::List => {
            let items = match value {
                serde_json::Value::String(text) => {
                    vec![serde_json::json!({"type": "text", "text": text})]
                }
                serde_json::Value::Array(items) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(|text| serde_json::json!({"type": "text", "text": text}))
                            .unwrap_or_else(|| item.clone())
                    })
                    .collect(),
                _ => bail!("list field requires a string or an array"),
            };
            Ok(serde_json::json!({"type": "DocumentList", "items": items}))
        }
        DocFieldKind::ParagraphList => {
            let items = match value {
                serde_json::Value::String(text) => vec![serde_json::json!({
                    "type": "DocumentText",
                    "content": [{"type": "text", "text": text}]
                })],
                serde_json::Value::Array(items) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(|text| {
                                serde_json::json!({
                                    "type": "DocumentText",
                                    "content": [{"type": "text", "text": text}]
                                })
                            })
                            .unwrap_or_else(|| item.clone())
                    })
                    .collect(),
                _ => bail!("paragraph list field requires a string or an array"),
            };
            Ok(serde_json::json!({
                "type": "DocumentParagraphList",
                "items": items
            }))
        }
        DocFieldKind::TopicList => {
            let items = match value {
                serde_json::Value::String(text) => vec![serde_json::json!({
                    "type": "topic",
                    "title": text,
                    "body": []
                })],
                serde_json::Value::Array(items) => items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => serde_json::json!({
                            "type": "topic",
                            "title": text,
                            "body": []
                        }),
                        other => other.clone(),
                    })
                    .collect(),
                _ => bail!("topic list field requires a string or an array"),
            };
            Ok(serde_json::json!({
                "type": "DocumentParagraphList",
                "items": items
            }))
        }
        DocFieldKind::Mermaid => {
            let source = value.as_str().context("mermaid field requires a string")?;
            Ok(serde_json::json!({"type": "mermaid", "source": source}))
        }
    }
}

fn json_scalar_text(value: &serde_json::Value) -> Result<String> {
    match value {
        serde_json::Value::String(text) => Ok(text.clone()),
        serde_json::Value::Number(number) => Ok(number.to_string()),
        serde_json::Value::Bool(flag) => Ok(flag.to_string()),
        _ => bail!("scalar field requires a string, number, or bool"),
    }
}

fn json_string_list(value: &serde_json::Value) -> Result<Vec<String>> {
    match value {
        serde_json::Value::String(text) => Ok(vec![text.clone()]),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .context("reference list requires strings")
            })
            .collect(),
        serde_json::Value::Null => Ok(Vec::new()),
        _ => bail!("reference field requires a string or an array of strings"),
    }
}

fn apply_json_field(
    repo: &Repository,
    qname: &str,
    field: &str,
    value: &serde_json::Value,
) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let (_, object) = repo.show_qname(qname)?;
    // Accept pre-rename field names for stories.
    let field = if matches!(object, Object::RequirementStory(_))
        && matches!(field, "users" | "supporting_users")
    {
        "supporters"
    } else {
        field
    };
    if let Ok(kind) = repo.document_field_kind(qname, field) {
        let document = json_document_value(kind, value)?;
        let projection = serde_json::json!({"fields": {field: document}});
        repo.import_doc_json(qname, &projection.to_string())?;
        return Ok(());
    }

    match object.get_property(field) {
        Ok(PropertyValue::String(_)) | Ok(PropertyValue::Int(_)) | Ok(PropertyValue::Bool(_)) => {
            let value = json_scalar_text(value)?;
            let value = normalize_scalar_value(field, &value)?;
            repo.set_scalar(qname, field, &value)?;
        }
        Ok(PropertyValue::StringRef(_)) | Ok(PropertyValue::StringRefList(_)) => {
            let targets = json_string_list(value)?;
            if matches!(object.get_property(field), Ok(PropertyValue::StringRef(_)))
                && targets.len() > 1
            {
                bail!("{field} accepts only one qname");
            }
            repo.set_refs(qname, field, &targets)?;
        }
        Ok(PropertyValue::StringList(_)) => {
            repo.set_strings(qname, field, &json_string_list(value)?)?;
        }
        Ok(PropertyValue::ObjectRef(_)) => {
            bail!("{field} is a structured field; create or update its child objects directly")
        }
        _ => bail!("{field} cannot be set from JSON"),
    }
    Ok(())
}

fn apply_json_fields(repo: &Repository, qname: &str, value: &serde_json::Value) -> Result<()> {
    let object = value.as_object().context("JSON must be an object")?;
    if let Some(fields) = object.get("fields") {
        let projection = serde_json::json!({ "fields": fields });
        repo.import_doc_json(qname, &projection.to_string())?;
    }
    if let Some(attributes) = object.get("attributes").and_then(|value| value.as_object()) {
        for (field, value) in attributes {
            apply_json_field(repo, qname, field, value)?;
        }
    }
    for (field, value) in object {
        if matches!(
            field.as_str(),
            "fields" | "attributes" | "qname" | "name" | "parent" | "kind" | "hash"
        ) {
            continue;
        }
        apply_json_field(repo, qname, field, value)?;
    }
    Ok(())
}

fn normalize_scalar_value(field: &str, value: &str) -> Result<String> {
    match field {
        "priority" => parse_priority(value)
            .map(|priority| priority.to_string())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid priority {value:?}; use core, primary, secondary, or peripheral"
                )
            }),
        "type" => parse_function_type(value)
            .map(|function_type| function_type.to_string())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid function type {value:?}; use operation, action, display, or notification"
                )
            }),
        "medium" => match value {
            "ui" | "1" => Ok("1".to_owned()),
            "cli" | "2" => Ok("2".to_owned()),
            _ => bail!("invalid interaction medium {value:?}; use ui or cli"),
        },
        "frequency" => parse_frequency(value)
            .map(|frequency| frequency.to_string())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid frequency {value:?}; use always, often, sometimes, or rarely"
                )
            }),
        _ => Ok(value.to_owned()),
    }
}

fn set_frequency(repo: &Repository, qname: &str, value: &str) -> Result<()> {
    let (_, object) = repo.show_qname(qname)?;
    if !matches!(object, Object::RequirementStory(_)) {
        bail!("--frequency only applies to requirement-story");
    }
    let value = normalize_scalar_value("frequency", value)?;
    repo.set_scalar(qname, "frequency", &value)?;
    Ok(())
}

fn set_function_type(repo: &Repository, qname: &str, value: &str) -> Result<()> {
    let value = normalize_scalar_value("type", value)?;
    repo.set_scalar(qname, "type", &value)?;
    Ok(())
}

fn replace_document_list(
    repo: &Repository,
    qname: &str,
    field: &str,
    values: &[String],
) -> Result<()> {
    let items = values
        .iter()
        .map(|text| serde_json::json!({"type": "text", "text": text}))
        .collect::<Vec<_>>();
    let projection = serde_json::json!({
        "fields": {
            field: {"type": "DocumentList", "items": items}
        }
    });
    repo.import_doc_json(qname, &projection.to_string())?;
    Ok(())
}

fn apply_generic_assignments(
    repo: &Repository,
    qname: &str,
    fields: &ObjectFieldArgs,
) -> Result<()> {
    if let Some(app_form) = fields.app_form.as_deref() {
        repo.set_document_text(qname, "app_form", app_form)?;
    }
    if !fields.users.is_empty() {
        repo.set_refs(qname, "users", &fields.users)?;
    }
    if let Some(protagonist) = fields.protagonist.as_deref() {
        repo.set_refs(qname, "protagonist", &[protagonist.to_owned()])?;
    }
    if !fields.supporters.is_empty() {
        repo.set_refs(qname, "supporters", &fields.supporters)?;
    }
    if !fields.functions.is_empty() {
        let (_, object) = repo.show_qname(qname)?;
        if matches!(object, Object::InteractionFlow(_)) {
            if fields.functions.len() != 1 {
                bail!("interaction-flow accepts exactly one --function");
            }
            repo.set_refs(qname, "function", &fields.functions)?;
        } else {
            repo.set_refs(qname, "functions", &fields.functions)?;
        }
    }
    let function_lists = [
        ("preconditions", fields.preconditions.as_slice()),
        ("inputs", fields.inputs.as_slice()),
        ("outputs", fields.outputs.as_slice()),
        ("effects", fields.effects.as_slice()),
    ];
    if function_lists.iter().any(|(_, values)| !values.is_empty()) {
        let (_, object) = repo.show_qname(qname)?;
        if !matches!(object, Object::RequirementFunction(_)) {
            bail!("--precondition/--input/--output/--effect only apply to requirement-function");
        }
        for (field, values) in function_lists {
            if !values.is_empty() {
                replace_document_list(repo, qname, field, values)?;
            }
        }
    }
    Ok(())
}

fn apply_user_fields(repo: &Repository, qname: &str, fields: &ObjectFieldArgs) -> Result<()> {
    for (field, value) in [
        ("display_name", fields.display_name.as_deref()),
        ("age", fields.age.as_deref()),
        ("occupation", fields.occupation.as_deref()),
    ] {
        if let Some(value) = value {
            repo.set_scalar(qname, field, value)?;
        }
    }
    if let Some(priority) = fields.priority.as_deref() {
        let value = normalize_scalar_value("priority", priority)?;
        repo.set_scalar(qname, "priority", &value)?;
    }
    for (field, values) in [
        ("situations", &fields.situations),
        ("hobbies", &fields.hobbies),
        ("needs", &fields.needs),
    ] {
        for value in values {
            repo.doc_list_item_add(qname, field, value)?;
        }
    }
    if !fields.stories.is_empty() {
        repo.set_refs(qname, "stories", &fields.stories)?;
    }
    Ok(())
}

/// Reject field flags the kind cannot hold, before `create` writes anything.
///
/// `arche create` writes the object first and applies the remaining fields afterwards,
/// so a flag validated at that point is a flag that exits non-zero after the object
/// exists. The same flags are rejected up front by `arche update`
/// (`update_object`), which made the two entries answer the same argument differently:
/// `create` exited 0 and dropped the value.
/// The fields a kind has a place for, as `arche create` spells them.
///
/// One rule, three entries. `arche create`, `arche update` and `arche batch` all
/// write records, and a field a kind cannot hold has to be refused by all of
/// them: `create` refused `--display-name` on a `technical-system`, while the
/// same plan sent through `arche batch` built the object, printed its qname and
/// exited 0 with the value silently gone.
fn kind_accepts_field(kind: &str, field: &str) -> bool {
    match field {
        "type" => kind == "requirement-function",
        "frequency" => kind == "requirement-story",
        "age" | "occupation" | "priority" | "situations" | "hobbies" | "needs" | "stories" => {
            kind == "requirement-user"
        }
        "display_name" => {
            interaction_element_kind(kind).is_some()
                || matches!(
                    kind,
                    "requirement-user"
                        | "requirement-story"
                        | "requirement-system"
                        | "requirement-module"
                        | "requirement-function"
                )
        }
        "medium" | "requirement_system" => kind == "interaction-system",
        "anchor" => kind == "interaction-tooltip",
        "modal" => kind == "interaction-dialog",
        "description" => kind == "interaction-flow",
        "properties" => interaction_element_kind(kind).is_some(),
        // Everything else is either written for every kind that has the
        // property (`position`, `notes`, `entry`, ...) or refused by the
        // property table when the kind has no such property at all.
        _ => true,
    }
}

fn check_field_applies(kind: &str, field: &str) -> Result<()> {
    if kind_accepts_field(kind, field) {
        return Ok(());
    }
    match field {
        "type" => bail!("--type only applies to requirement-function"),
        "frequency" => bail!("--frequency only applies to requirement-story"),
        "age" | "occupation" | "priority" | "situations" | "hobbies" | "needs" | "stories" => {
            bail!(
                "--age/--occupation/--priority/--situation/--hobby/--need/--story only apply to requirement-user"
            )
        }
        "display_name" => bail!(
            "--display-name only applies to interaction elements and requirement-{{user,story,system,module,function}}"
        ),
        "medium" => bail!("--medium only applies to interaction-system"),
        "requirement_system" => bail!("--requirement-system only applies to interaction-system"),
        "anchor" => bail!("--anchor only applies to interaction-tooltip"),
        "modal" => bail!("--modal only applies to interaction-dialog"),
        "description" => bail!("--description only applies to interaction-flow"),
        "properties" => bail!("--properties only applies to interaction elements"),
        other => bail!("{other} does not apply to {kind}"),
    }
}

fn validate_create_flags(kind: &str, fields: &ObjectFieldArgs) -> Result<()> {
    let present = [
        ("type", fields.function_type.is_some()),
        ("frequency", fields.frequency.is_some()),
        ("age", fields.age.is_some()),
        ("occupation", fields.occupation.is_some()),
        ("priority", fields.priority.is_some()),
        ("situations", !fields.situations.is_empty()),
        ("hobbies", !fields.hobbies.is_empty()),
        ("needs", !fields.needs.is_empty()),
        ("stories", !fields.stories.is_empty()),
        ("display_name", fields.display_name.is_some()),
        ("medium", fields.medium.is_some()),
        ("requirement_system", fields.requirement_system.is_some()),
        ("anchor", fields.anchor.is_some()),
        ("modal", fields.modal.is_some()),
        ("description", fields.description.is_some()),
        ("properties", fields.properties.is_some()),
    ];
    for (field, present) in present {
        if present {
            check_field_applies(kind, field)?;
        }
    }
    Ok(())
}

/// Apply every field `create` writes after the object exists.
///
/// Kept in one place so the caller can add the "the object is already here" context to
/// any failure of these steps in one place (`Command::Create`).
fn apply_created_fields(
    repo: &Repository,
    qname_text: &str,
    fields: &ObjectFieldArgs,
    json: Option<&serde_json::Value>,
    at: Option<&str>,
) -> Result<()> {
    if let Some(position) = fields.position.as_deref() {
        repo.set_position(qname_text, position)?;
    }
    if !fields.notes.is_empty() {
        repo.set_strings(qname_text, "notes", &fields.notes)?;
    }
    if let Some(entry) = fields.entry.as_deref() {
        repo.set_refs(qname_text, "entry", &[entry.to_owned()])?;
    }
    if !fields.elements.is_empty() {
        repo.set_object_refs(qname_text, "elements", &fields.elements)?;
    }
    if let Some(properties) = fields.properties.as_deref() {
        repo.set_scalar(qname_text, "properties", properties)?;
    }
    apply_interaction_data(repo, qname_text, fields)?;
    if let Some(frequency) = fields.frequency.as_deref() {
        set_frequency(repo, qname_text, frequency)?;
    }
    apply_generic_assignments(repo, qname_text, fields)?;
    if let Some(json) = json {
        apply_json_fields(repo, qname_text, json)?;
    }
    if let Some(anchor) = at {
        let (_, object) = repo.show_qname(qname_text)?;
        let parent_qname = repo.resolve(object.parent())?;
        repo.place_child(&parent_qname, qname_text, anchor)?;
    }
    Ok(())
}

fn update_object(repo: &Repository, qname: &str, fields: &ObjectFieldArgs) -> Result<()> {
    if fields.parent.is_some() {
        bail!(
            "cannot update --parent; the parent is part of the object qname. Recreate the object under the new parent instead"
        );
    }
    if fields.prototype.is_some() {
        bail!(
            "cannot update --prototype; the prototype is part of the technical-method identity. Recreate the method instead"
        );
    }

    let (_, object) = repo.show_qname(qname)?;
    match &object {
        Object::InteractionElement(element) => {
            interaction_data_patch(element.kind_str(), fields)?;
        }
        _ if interaction_data_flags_present(fields) => {
            bail!("interaction fields only apply to interaction objects");
        }
        _ => {}
    }
    let is_user = matches!(object, Object::RequirementUser(_));
    let is_function = matches!(object, Object::RequirementFunction(_));
    let is_story = matches!(object, Object::RequirementStory(_));
    if fields.function_type.is_some() && !is_function {
        bail!("--type only applies to requirement-function");
    }
    if fields.frequency.is_some() && !is_story {
        bail!("--frequency only applies to requirement-story");
    }
    let user_only = fields.age.is_some()
        || fields.occupation.is_some()
        || fields.priority.is_some()
        || !fields.situations.is_empty()
        || !fields.hobbies.is_empty()
        || !fields.needs.is_empty()
        || !fields.stories.is_empty();
    if user_only && !is_user {
        bail!(
            "--age/--occupation/--priority/--situation/--hobby/--need/--story only apply to requirement-user"
        );
    }

    let mut changed = false;
    if is_user {
        apply_user_fields(repo, qname, fields)?;
        changed |= fields.display_name.is_some() || user_only;
    } else if let Some(display_name) = fields.display_name.as_deref() {
        repo.set_scalar(qname, "display_name", display_name)?;
        changed = true;
    }
    if let Some(function_type) = fields.function_type.as_deref() {
        set_function_type(repo, qname, function_type)?;
        changed = true;
    }
    if let Some(requirement_system) = fields.requirement_system.as_deref() {
        repo.set_refs(
            qname,
            "requirement_system",
            &[requirement_system.to_owned()],
        )?;
        changed = true;
    }
    if let Some(medium) = fields.medium.as_deref() {
        let value = match medium {
            "ui" => "1",
            "cli" => "2",
            other => bail!("invalid medium {other:?}; use ui or cli"),
        };
        repo.set_scalar(qname, "medium", value)?;
        changed = true;
    }
    for (field, value) in [
        ("namespace", fields.namespace.as_deref()),
        ("file", fields.file.as_deref()),
        ("module", fields.module.as_deref()),
    ] {
        if let Some(value) = value {
            repo.set_string_ref(qname, field, value)?;
            changed = true;
        }
    }
    if let Some(source) = fields.source.as_deref() {
        repo.set_source(qname, source)?;
        changed = true;
    }
    if let Some(position) = fields.position.as_deref() {
        repo.set_position(qname, position)?;
        changed = true;
    }
    if !fields.notes.is_empty() {
        repo.set_strings(qname, "notes", &fields.notes)?;
        changed = true;
    }
    if let Some(entry) = fields.entry.as_deref() {
        repo.set_refs(qname, "entry", &[entry.to_owned()])?;
        changed = true;
    }
    if !fields.elements.is_empty() {
        repo.set_object_refs(qname, "elements", &fields.elements)?;
        changed = true;
    }
    if let Some(properties) = fields.properties.as_deref() {
        repo.set_scalar(qname, "properties", properties)?;
        changed = true;
    }
    if apply_interaction_data(repo, qname, fields)? {
        changed = true;
    }
    if let Some(description) = fields.description.as_deref() {
        repo.set_scalar(qname, "description", description)?;
        changed = true;
    }
    if let Some(frequency) = fields.frequency.as_deref() {
        set_frequency(repo, qname, frequency)?;
        changed = true;
    }
    if fields.app_form.is_some()
        || !fields.users.is_empty()
        || fields.protagonist.is_some()
        || !fields.supporters.is_empty()
        || !fields.functions.is_empty()
        || !fields.preconditions.is_empty()
        || !fields.inputs.is_empty()
        || !fields.outputs.is_empty()
        || !fields.effects.is_empty()
    {
        apply_generic_assignments(repo, qname, fields)?;
        changed = true;
    }
    if let Some(source) = fields.json.as_deref() {
        let json = read_json_value(source)?;
        apply_json_fields(repo, qname, &json)?;
        changed = true;
    }
    if !changed {
        bail!("nothing to update; pass at least one field flag");
    }
    Ok(())
}

const INTERACTION_ELEMENT_KINDS: &[&str] = &[
    "page",
    "panel",
    "dialog",
    "menu",
    "notification",
    "tooltip",
    "button",
    "link",
    "text",
    "image",
    "badge",
    "avatar",
    "progress",
    "chart",
    "divider",
    "text-input",
    "number-input",
    "password-input",
    "textarea",
    "select",
    "combobox",
    "checkbox",
    "radio-group",
    "switch",
    "date-picker",
    "date-range-picker",
    "time-picker",
    "slider",
    "file-upload",
    "rich-text-editor",
    "code-editor",
    "table",
    "list",
    "tree",
    "pagination",
    "command",
    "mode",
];

/// Maps a concrete CLI kind such as `interaction-text-input` to its element kind.
fn interaction_element_kind(kind: &str) -> Option<&'static str> {
    let suffix = kind.strip_prefix("interaction-")?;
    INTERACTION_ELEMENT_KINDS
        .iter()
        .copied()
        .find(|element_kind| *element_kind == suffix)
}

/// Returns whether a data field belongs to a concrete interaction type.
fn interaction_field_allowed(kind: &str, field: &str) -> bool {
    // One table: a kind/field pair is allowed exactly when it is listed here.
    matches!(
        (kind, field),
        ("button" | "link" | "badge", "text")
            | ("text", "content")
            | ("progress", "label" | "value_description")
            | (
                "chart",
                "chart_type" | "data_description" | "axes_description"
            )
            | ("divider", "orientation")
            | (
                "text-input",
                "label" | "placeholder" | "required" | "default" | "validation"
            )
            | (
                "number-input",
                "label"
                    | "placeholder"
                    | "required"
                    | "default"
                    | "min"
                    | "max"
                    | "step"
                    | "validation"
            )
            | (
                "password-input",
                "label" | "placeholder" | "required" | "validation"
            )
            | (
                "textarea",
                "label" | "placeholder" | "required" | "default" | "rows" | "validation"
            )
            | (
                "select" | "combobox",
                "label"
                    | "options_description"
                    | "multiple"
                    | "required"
                    | "default"
                    | "placeholder"
            )
            | ("checkbox", "label" | "default" | "required")
            | (
                "radio-group",
                "label" | "options_description" | "required" | "default"
            )
            | ("switch", "label" | "default")
            | (
                "date-picker",
                "label" | "placeholder" | "format" | "required" | "validation"
            )
            | (
                "date-range-picker",
                "label" | "format" | "required" | "validation"
            )
            | (
                "time-picker",
                "label" | "placeholder" | "format" | "required" | "validation"
            )
            | ("slider", "label" | "min" | "max" | "step" | "default")
            | (
                "file-upload",
                "label" | "accept" | "max_size" | "multiple" | "required"
            )
            | (
                "rich-text-editor",
                "label" | "placeholder" | "required" | "toolbar" | "validation"
            )
            | (
                "code-editor",
                "label" | "language" | "required" | "validation"
            )
            | ("table", "columns" | "data_description" | "selection")
            | (
                "list",
                "data_description" | "item_description" | "selection"
            )
            | (
                "tree",
                "data_description" | "node_description" | "selection"
            )
            | ("pagination", "page_size")
            | ("dialog", "modal")
            | ("tooltip", "anchor")
            | ("command", "parameters")
            | ("mode", "prompt_text" | "commands")
    )
}

fn interaction_data_flags_present(fields: &ObjectFieldArgs) -> bool {
    fields.text.is_some()
        || fields.label.is_some()
        || fields.content.is_some()
        || fields.placeholder.is_some()
        || fields.options_description.is_some()
        || !fields.columns.is_empty()
        || !fields.toolbar.is_empty()
        || fields.validation.is_some()
        || fields.format.is_some()
        || fields.language.is_some()
        || fields.required.is_some()
        || fields.default_value.is_some()
        || fields.min.is_some()
        || fields.max.is_some()
        || fields.step.is_some()
        || fields.multiple.is_some()
        || fields.selection.is_some()
        || !fields.accept.is_empty()
        || fields.max_size.is_some()
        || fields.rows.is_some()
        || fields.page_size.is_some()
        || fields.orientation.is_some()
        || fields.chart_type.is_some()
        || fields.data_description.is_some()
        || fields.axes_description.is_some()
        || fields.value_description.is_some()
        || fields.item_description.is_some()
        || fields.node_description.is_some()
        || fields.prompt_text.is_some()
        || !fields.commands.is_empty()
        || !fields.parameters.is_empty()
        || fields.modal.is_some()
        || fields.anchor.is_some()
}

/// Builds and validates the typed fields for a concrete interaction type.
fn interaction_data_patch(
    kind: &str,
    fields: &ObjectFieldArgs,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut data = serde_json::Map::new();
    let mut insert = |field: &str, value: serde_json::Value| -> Result<()> {
        if !interaction_field_allowed(kind, field) {
            bail!("interaction-{kind} has no field {field}");
        }
        data.insert(field.to_owned(), value);
        Ok(())
    };

    if let Some(text) = fields.text.as_deref() {
        insert("text", text.into())?;
    }
    if let Some(label) = fields.label.as_deref() {
        insert("label", label.into())?;
    }
    if let Some(content) = fields.content.as_deref() {
        insert("content", content.into())?;
    }
    if let Some(placeholder) = fields.placeholder.as_deref() {
        insert("placeholder", placeholder.into())?;
    }
    if let Some(options) = fields.options_description.as_deref() {
        insert("options_description", options.into())?;
    }
    if !fields.columns.is_empty() {
        insert("columns", serde_json::json!(fields.columns))?;
    }
    if !fields.toolbar.is_empty() {
        insert("toolbar", serde_json::json!(fields.toolbar))?;
    }
    if let Some(validation) = fields.validation.as_deref() {
        insert("validation", validation.into())?;
    }
    if let Some(format) = fields.format.as_deref() {
        insert("format", format.into())?;
    }
    if let Some(language) = fields.language.as_deref() {
        insert("language", language.into())?;
    }
    if let Some(required) = fields.required {
        insert("required", required.into())?;
    }
    if let Some(default) = fields.default_value.as_deref() {
        let value = match kind {
            "checkbox" | "switch" => match default {
                "true" => serde_json::Value::Bool(true),
                "false" => serde_json::Value::Bool(false),
                _ => bail!("interaction-{kind} --default expects true or false"),
            },
            "slider" => serde_json::Value::Number(
                default
                    .parse::<i64>()
                    .with_context(|| "interaction-slider --default expects an integer")?
                    .into(),
            ),
            _ => default.into(),
        };
        insert("default", value)?;
    }
    if let Some(min) = fields.min {
        insert("min", min.into())?;
    }
    if let Some(max) = fields.max {
        insert("max", max.into())?;
    }
    if let Some(step) = fields.step {
        insert("step", step.into())?;
    }
    if let Some(multiple) = fields.multiple {
        insert("multiple", multiple.into())?;
    }
    if let Some(selection) = fields.selection.as_deref() {
        match selection {
            "none" | "single" | "multiple" => {}
            other => bail!("invalid selection {other:?}; use none, single, or multiple"),
        }
        insert("selection", selection.into())?;
    }
    if !fields.accept.is_empty() {
        insert("accept", serde_json::json!(fields.accept))?;
    }
    if let Some(max_size) = fields.max_size {
        insert("max_size", max_size.into())?;
    }
    if let Some(rows) = fields.rows {
        insert("rows", rows.into())?;
    }
    if let Some(page_size) = fields.page_size {
        insert("page_size", page_size.into())?;
    }
    if let Some(orientation) = fields.orientation.as_deref() {
        match orientation {
            "horizontal" | "vertical" => {}
            other => bail!("invalid orientation {other:?}; use horizontal or vertical"),
        }
        insert("orientation", orientation.into())?;
    }
    if let Some(chart_type) = fields.chart_type.as_deref() {
        match chart_type {
            "line" | "bar" | "pie" | "area" | "scatter" => {}
            other => bail!("invalid chart type {other:?}; use line, bar, pie, area, or scatter"),
        }
        insert("chart_type", chart_type.into())?;
    }
    if let Some(description) = fields.data_description.as_deref() {
        insert("data_description", description.into())?;
    }
    if let Some(description) = fields.axes_description.as_deref() {
        insert("axes_description", description.into())?;
    }
    if let Some(description) = fields.value_description.as_deref() {
        insert("value_description", description.into())?;
    }
    if let Some(description) = fields.item_description.as_deref() {
        insert("item_description", description.into())?;
    }
    if let Some(description) = fields.node_description.as_deref() {
        insert("node_description", description.into())?;
    }
    if let Some(prompt_text) = fields.prompt_text.as_deref() {
        insert("prompt_text", prompt_text.into())?;
    }
    if !fields.commands.is_empty() {
        insert("commands", serde_json::json!(fields.commands))?;
    }
    if !fields.parameters.is_empty() {
        let mut parameters = Vec::with_capacity(fields.parameters.len());
        for parameter in &fields.parameters {
            let value: serde_json::Value = serde_json::from_str(parameter)
                .with_context(|| format!("parse --parameter {parameter:?}"))?;
            if !value.is_object() {
                bail!("--parameter expects a JSON object, got {parameter:?}");
            }
            parameters.push(value);
        }
        insert("parameters", serde_json::Value::Array(parameters))?;
    }
    if let Some(modal) = fields.modal {
        insert("modal", modal.into())?;
    }
    if let Some(anchor) = fields.anchor.as_deref() {
        insert("anchor", anchor.into())?;
    }

    Ok(data)
}

/// Applies typed interaction fields after the object exists.
///
/// Returns whether any field was applied. Fields that do not belong to the
/// concrete interaction type are rejected.
fn apply_interaction_data(
    repo: &Repository,
    qname: &str,
    fields: &ObjectFieldArgs,
) -> Result<bool> {
    if !interaction_data_flags_present(fields) {
        return Ok(false);
    }
    let (_, object) = repo.show_qname(qname)?;
    let Object::InteractionElement(element) = object else {
        bail!("interaction fields only apply to interaction objects");
    };
    let kind = element.kind_str();
    let existing = element.properties_json();
    let mut data: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&existing)
        .with_context(|| format!("{qname}.properties is not valid JSON"))?;
    data.extend(interaction_data_patch(kind, fields)?);
    let text = serde_json::to_string(&serde_json::Value::Object(data))
        .context("serialize interaction properties")?;
    repo.set_scalar(qname, "properties", &text)?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn create_object(
    repo: &Repository,
    kind: &str,
    name: Option<&str>,
    parent: Option<&str>,
    namespace: Option<&str>,
    prototype: Option<&str>,
    source: Option<&str>,
    file: Option<&str>,
    module: Option<&str>,
    display_name: Option<&str>,
    function_type: Option<&str>,
    medium: Option<&str>,
    requirement_system: Option<&str>,
    anchor: Option<&str>,
    modal: Option<bool>,
    description: Option<&str>,
    flow_function: Option<&str>,
) -> Result<(SymbolHash, ObjectHash)> {
    // The same rule as `arche create`'s flag checks and `arche batch`: a value
    // the kind has no place for is refused before the first record is written,
    // instead of being accepted and then found nowhere in the record.
    for (field, present) in [
        ("type", function_type.is_some()),
        ("display_name", display_name.is_some()),
        ("medium", medium.is_some()),
        ("requirement_system", requirement_system.is_some()),
        ("anchor", anchor.is_some()),
        ("modal", modal.is_some()),
        ("description", description.is_some()),
    ] {
        if present {
            check_field_applies(kind, field)?;
        }
    }
    let require_parent =
        || parent.ok_or_else(|| anyhow::anyhow!("{kind} requires --parent <qname>"));
    let require_name = || name.ok_or_else(|| anyhow::anyhow!("{kind} requires --name <name>"));
    let required_display_name = if interaction_element_kind(kind).is_some() {
        Some(
            display_name
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("{kind} requires --display-name <控件名称>"))?,
        )
    } else {
        match kind {
            "requirement-story" => Some(display_name.ok_or_else(|| {
                anyhow::anyhow!("requirement-story requires --display-name <故事名称>")
            })?),
            "requirement-system" => Some(display_name.ok_or_else(|| {
                anyhow::anyhow!("requirement-system requires --display-name <系统名称>")
            })?),
            "requirement-module" => Some(display_name.ok_or_else(|| {
                anyhow::anyhow!("requirement-module requires --display-name <模块名称>")
            })?),
            "requirement-function" => Some(display_name.ok_or_else(|| {
                anyhow::anyhow!("requirement-function requires --display-name <功能名称>")
            })?),
            _ => None,
        }
    };
    let required_function_type = if kind == "requirement-function" {
        let text = function_type.ok_or_else(|| {
            anyhow::anyhow!(
                "requirement-function requires --type operation|action|display|notification"
            )
        })?;
        Some(parse_function_type(text).ok_or_else(|| {
            anyhow::anyhow!(
                "invalid function type {text:?}; use operation, action, display, or notification"
            )
        })?)
    } else {
        None
    };
    let (qname, _) = match kind {
        "technical-system" => repo.create_technical_system(require_name()?),
        "technical-module" => repo.create_technical_module(require_parent()?, require_name()?),
        "technical-layer" => repo.create_technical_layer(require_parent()?, require_name()?),
        "technical-namespace" => {
            repo.create_technical_namespace(require_parent()?, require_name()?)
        }
        "technical-class" => repo.create_technical_class(parent, namespace, require_name()?),
        "technical-struct" => repo.create_technical_struct(parent, namespace, require_name()?),
        "technical-enum" => repo.create_technical_enum(parent, namespace, require_name()?),
        "technical-interface" => {
            repo.create_technical_interface(parent, namespace, require_name()?)
        }
        "technical-mixin" => repo.create_technical_mixin(parent, namespace, require_name()?),
        "technical-function" => {
            let namespace = namespace.ok_or_else(|| {
                anyhow::anyhow!("technical-function requires --namespace <qname>")
            })?;
            repo.create_technical_function(namespace, require_name()?)
        }
        "technical-method" => {
            let prototype = prototype
                .ok_or_else(|| anyhow::anyhow!("technical-method requires --prototype <text>"))?;
            repo.create_technical_method(require_parent()?, prototype)
        }
        "technical-part" => {
            let source = source
                .ok_or_else(|| anyhow::anyhow!("technical-part requires --source <path:lines>"))?;
            repo.create_technical_part(require_parent()?, source)
        }
        "requirement-user" => {
            bail!(
                "requirement-user requires --display-name; use `arche create requirement-user --name <role-id>`"
            )
        }
        "requirement-story" => repo.create_requirement_story(require_name()?),
        "requirement-system" => repo.create_requirement_system(require_name()?),
        "requirement-module" => repo.create_requirement_module(require_parent()?, require_name()?),
        "requirement-function" => {
            repo.create_requirement_function(require_parent()?, require_name()?)
        }
        "interaction-system" => {
            let requirement_system = requirement_system.ok_or_else(|| {
                anyhow::anyhow!("interaction-system requires --requirement-system <qname>")
            })?;
            let medium = match medium.unwrap_or("ui") {
                "ui" => 1,
                "cli" => 2,
                other => bail!("invalid medium {other:?}; use ui or cli"),
            };
            repo.create_interaction_system(require_name()?, requirement_system, medium)
        }
        "interaction-page" => repo.create_interaction_page(
            require_parent()?,
            require_name()?,
            display_name
                .ok_or_else(|| anyhow::anyhow!("interaction-page requires --display-name"))?,
        ),
        "interaction-panel" => repo.create_interaction_panel(
            require_parent()?,
            require_name()?,
            display_name
                .ok_or_else(|| anyhow::anyhow!("interaction-panel requires --display-name"))?,
        ),
        "interaction-dialog" => repo.create_interaction_dialog(
            require_parent()?,
            require_name()?,
            display_name
                .ok_or_else(|| anyhow::anyhow!("interaction-dialog requires --display-name"))?,
            modal.unwrap_or(true),
        ),
        "interaction-menu" => repo.create_interaction_menu(require_parent()?, require_name()?),
        "interaction-notification" => {
            repo.create_interaction_notification(require_parent()?, require_name()?)
        }
        "interaction-tooltip" => {
            let anchor = anchor
                .ok_or_else(|| anyhow::anyhow!("interaction-tooltip requires --anchor <qname>"))?;
            repo.create_interaction_tooltip(require_parent()?, require_name()?, anchor)
        }
        other if interaction_element_kind(other).is_some() => {
            let element_kind = interaction_element_kind(other).expect("checked");
            repo.create_interaction_element(require_parent()?, require_name()?, element_kind)
        }
        "interaction-flow-directory" => {
            repo.create_interaction_flow_directory(require_parent()?, require_name()?)
        }
        "interaction-flow" => {
            let function = flow_function
                .ok_or_else(|| anyhow::anyhow!("interaction-flow requires --function <qname>"))?;
            let description = description
                .ok_or_else(|| anyhow::anyhow!("interaction-flow requires --description"))?;
            repo.create_interaction_flow(require_parent()?, function, description)
        }
        other => bail!(
            "unsupported object kind {other}; supported: technical-system, \
             technical-module, technical-layer, technical-namespace, technical-class, \
             technical-struct, technical-enum, technical-interface, technical-method, \
             technical-function, technical-mixin, technical-part, requirement-user, \
             requirement-story, requirement-system, requirement-module, \
             requirement-function, interaction-system, interaction-flow, \
             interaction-flow-directory, interaction-page, interaction-button, ... \
             (run `arche help interaction` for all interaction types)"
        ),
    }?;
    let qname_text = repo.resolve(qname)?;
    if let Some(display_name) = required_display_name {
        repo.set_scalar(&qname_text, "display_name", display_name)?;
    }
    if let Some(function_type) = required_function_type {
        repo.set_scalar(&qname_text, "type", &function_type.to_string())?;
    }
    if let Some(file) = file {
        repo.set_string_ref(&qname_text, "file", file)?;
    }
    if let Some(module) = module {
        repo.set_string_ref(&qname_text, "module", module)?;
    }
    if let Some(source) = source
        && kind != "technical-part"
    {
        repo.set_source(&qname_text, source)?;
    }
    let (hash, _) = repo.show_qname(&qname_text)?;
    Ok((qname, hash))
}

fn batch(repo: &Repository, file: &str) -> Result<()> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("read batch JSON file {file}"))?;
    let plan: serde_json::Value = serde_json::from_str(&text).context("parse batch JSON")?;
    let mut created = 0;

    // New format: the whole plan is an array of operations. Each operation can
    // describe an object tree.
    if let Some(operations) = plan.as_array() {
        for operation in operations {
            created += batch_operation(repo, operation)?;
        }
        println!("applied {created} batch entries");
        return Ok(());
    }

    // Backward-compatible flat format.
    if let Some(objects) = plan.get("objects").and_then(|value| value.as_array()) {
        for object in objects {
            batch_create_flat(repo, object)?;
            created += 1;
        }
    }
    if let Some(documents) = plan.get("documents").and_then(|value| value.as_array()) {
        for document in documents {
            let qname = document
                .get("qname")
                .and_then(|value| value.as_str())
                .context("batch document requires qname")?;
            let fields = document
                .get("fields")
                .cloned()
                .context("batch document requires fields")?;
            let projection = serde_json::json!({ "fields": fields });
            repo.import_doc_json(qname, &projection.to_string())?;
            created += 1;
        }
    }
    println!("applied {created} batch entries");
    Ok(())
}

fn batch_operation(repo: &Repository, operation: &serde_json::Value) -> Result<usize> {
    let object = operation
        .as_object()
        .context("batch operation must be an object")?;
    let op = object
        .get("op")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("create");
    match op {
        "create" => {
            batch_create_node(repo, operation, None)?;
            Ok(1)
        }
        "update" => {
            batch_update_node(repo, operation)?;
            Ok(1)
        }
        "delete" => {
            let qname = object
                .get("qname")
                .and_then(serde_json::Value::as_str)
                .context("delete operation requires qname")?;
            let recursive = object
                .get("recursive")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let force = object
                .get("force")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            repo.remove_objects(&[qname.to_owned()], force, recursive)?;
            Ok(1)
        }
        other => bail!("unknown batch operation {other:?}"),
    }
}

fn batch_create_node(
    repo: &Repository,
    node: &serde_json::Value,
    default_parent: Option<&str>,
) -> Result<String> {
    let object = node.as_object().context("create node must be an object")?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .context("create node requires kind")?;
    let mut flat = object.clone();
    if flat
        .get("parent")
        .and_then(serde_json::Value::as_str)
        .is_none()
        && let Some(parent) = default_parent
    {
        flat.insert(
            "parent".to_owned(),
            serde_json::Value::String(parent.to_owned()),
        );
    }
    validate_flat_create_fields(kind, object)?;
    let (qname, _) = batch_create_flat(repo, &serde_json::Value::Object(flat))?;

    batch_apply_node_fields(repo, &qname, kind, node, true)?;

    if let Some(children) = object.get("children").and_then(serde_json::Value::as_array) {
        for child in children {
            batch_create_node(repo, child, Some(&qname))?;
        }
    }
    if let Some(at) = object.get("at").and_then(serde_json::Value::as_str) {
        let (_, created) = repo.show_qname(&qname)?;
        let parent = repo.resolve(created.parent())?;
        repo.place_child(&parent, &qname, at)?;
    }
    Ok(qname)
}

fn batch_create_flat(
    repo: &Repository,
    object: &serde_json::Value,
) -> Result<(String, ObjectHash)> {
    let field = |name: &str| object.get(name).and_then(|value| value.as_str());
    let kind = field("kind").context("batch object requires kind")?;
    let (qname, _) = if kind == "requirement-user" {
        let name = field("name").context("requirement-user requires name")?;
        let display_name =
            field("display_name").context("requirement-user requires display_name")?;
        let (qname, _) = repo.create_requirement_user(name, display_name)?;
        let qname_text = repo.resolve(qname)?;
        apply_batch_user_fields(repo, &qname_text, object)?;
        let hash = repo.find_by_qname(&qname_text)?;
        (qname, hash)
    } else {
        create_object(
            repo,
            kind,
            field("name"),
            field("parent"),
            field("namespace"),
            field("prototype"),
            field("source"),
            field("file"),
            field("module"),
            field("display_name"),
            field("type"),
            field("medium"),
            field("requirement_system"),
            field("anchor"),
            None,
            field("description"),
            field("function"),
        )?
    };
    let qname_text = repo.resolve(qname)?;
    if let Some(position) = field("position") {
        repo.set_position(&qname_text, position)?;
    }
    if kind == "requirement-story"
        && let Some(frequency) = field("frequency")
    {
        set_frequency(repo, &qname_text, frequency)?;
    }
    if kind == "requirement-function" {
        apply_batch_function_fields(repo, &qname_text, object)?;
    }
    if interaction_element_kind(kind).is_some()
        && let Some(properties) = object.get("properties")
    {
        repo.set_scalar(&qname_text, "properties", &properties.to_string())?;
    }
    let hash = repo.find_by_qname(&qname_text)?;
    println!("{qname_text}");
    println!("object {}", hash.to_hex());
    Ok((qname_text, hash))
}

const PLAN_META: &[&str] = &[
    "op",
    "kind",
    "name",
    "parent",
    "display_name",
    "at",
    "children",
];

const FLAT_CREATE_FIELDS: &[&str] = &[
    "kind",
    "name",
    "parent",
    "namespace",
    "prototype",
    "source",
    "file",
    "module",
    "display_name",
    "type",
    "medium",
    "requirement_system",
    "anchor",
    "description",
    "function",
    "position",
    "frequency",
    "properties",
    "preconditions",
    "inputs",
    "outputs",
    "effects",
    "age",
    "occupation",
    "priority",
    "situations",
    "hobbies",
    "needs",
    "stories",
];

/// Refuse a plan entry whose flat field the kind cannot hold, **before** it is written.
///
/// `arche create` runs the same judgement through `validate_create_flags`, and
/// `batch_apply_node_fields` runs it for the fields it writes after the object exists - so
/// a plan carrying `display_name` for a `technical-system` used to reach `create_object`,
/// which writes nothing for a field the kind has no property for, and the refusal came
/// only afterwards, leaving the object behind. `kind_accepts_field` stays the one place
/// that decides the combination; this helper only says when the batch path asks it.
fn validate_flat_create_fields(
    kind: &str,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    for key in object.keys() {
        if FLAT_CREATE_FIELDS.contains(&key.as_str()) {
            check_field_applies(kind, key)?;
        }
    }
    Ok(())
}

fn batch_apply_node_fields(
    repo: &Repository,
    qname: &str,
    kind: &str,
    node: &serde_json::Value,
    creating: bool,
) -> Result<()> {
    let object = node.as_object().context("node must be an object")?;
    let element_kind = interaction_element_kind(kind);
    let mut properties = serde_json::Map::new();
    let mut has_properties = false;
    for (key, value) in object {
        if PLAN_META.contains(&key.as_str()) {
            continue;
        }
        if let Some(element_kind) = element_kind
            && interaction_field_allowed(element_kind, key)
        {
            properties.insert(key.clone(), value.clone());
            has_properties = true;
            continue;
        }
        if creating && FLAT_CREATE_FIELDS.contains(&key.as_str()) {
            // The flat fields are written by `batch_create_flat`; a field the
            // kind cannot hold is refused here rather than reaching the record
            // as nothing. Same rule as `arche create` (see `kind_accepts_field`).
            check_field_applies(kind, key)?;
            continue;
        }
        apply_json_field(repo, qname, key, value)?;
    }
    if has_properties {
        merge_interaction_properties(repo, qname, properties)?;
    }
    Ok(())
}

fn merge_interaction_properties(
    repo: &Repository,
    qname: &str,
    patch: serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    let (_, object) = repo.show_qname(qname)?;
    let Object::InteractionElement(element) = object else {
        bail!("{qname} is not an interaction element");
    };
    let mut data: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&element.properties_json())
            .with_context(|| format!("{qname}.properties is not valid JSON"))?;
    data.extend(patch);
    repo.set_scalar(
        qname,
        "properties",
        &serde_json::Value::Object(data).to_string(),
    )?;
    Ok(())
}

fn batch_update_node(repo: &Repository, node: &serde_json::Value) -> Result<()> {
    let object = node.as_object().context("update node must be an object")?;
    let qname = object
        .get("qname")
        .and_then(serde_json::Value::as_str)
        .context("update node requires qname")?;
    let (_, current) = repo.show_qname(qname)?;

    if let Some(children) = object.get("children").and_then(serde_json::Value::as_array) {
        for child in children {
            batch_create_node(repo, child, Some(qname))?;
        }
    }

    let element_kind = match &current {
        Object::InteractionElement(value) => Some(value.kind_str()),
        _ => None,
    };
    let mut properties = serde_json::Map::new();
    let mut has_properties = false;
    for (key, value) in object {
        if matches!(
            key.as_str(),
            "op" | "qname" | "children" | "at" | "kind" | "name" | "parent"
        ) {
            continue;
        }
        if key == "properties" {
            if let Some(values) = value.as_object() {
                properties.extend(values.clone());
                has_properties = true;
            }
            continue;
        }
        if let Some(element_kind) = element_kind
            && interaction_field_allowed(element_kind, key)
        {
            properties.insert(key.clone(), value.clone());
            has_properties = true;
            continue;
        }
        if value.is_array()
            && let Ok(property) = current.get_property(key)
        {
            match property {
                PropertyValue::ObjectRef(list_hash) => {
                    let Object::ObjectList(list) = repo.read(list_hash)? else {
                        apply_json_field(repo, qname, key, value)?;
                        continue;
                    };
                    let existing = list
                        .items()
                        .iter()
                        .map(|item| repo.read(*item).map(|object| object.qname()))
                        .collect::<Result<Vec<_>>>()?;
                    for entry in value.as_array().expect("array checked") {
                        if let Some(reference) =
                            entry.get("ref").and_then(serde_json::Value::as_str)
                        {
                            let symbol = repo.intern(reference)?;
                            if !existing.contains(&symbol) {
                                bail!(
                                    "{key} is an ownership list; {reference} cannot be attached as an existing child"
                                );
                            }
                            continue;
                        }
                        batch_create_node(repo, entry, Some(qname))?;
                    }
                    continue;
                }
                PropertyValue::ObjectRefList(list) => {
                    let existing = list
                        .as_slice()
                        .iter()
                        .map(|item| repo.read(*item).map(|object| object.qname()))
                        .collect::<Result<Vec<_>>>()?;
                    for entry in value.as_array().expect("array checked") {
                        if let Some(reference) =
                            entry.get("ref").and_then(serde_json::Value::as_str)
                        {
                            let symbol = repo.intern(reference)?;
                            if !existing.contains(&symbol) {
                                bail!(
                                    "{key} is an ownership list; {reference} cannot be attached as an existing child"
                                );
                            }
                            continue;
                        }
                        batch_create_node(repo, entry, Some(qname))?;
                    }
                    continue;
                }
                PropertyValue::StringRefList(_) => {
                    // A reference list in a plan is the whole list, exactly as
                    // `arche update --json` reads it: the same field name used
                    // to mean "replace" on `update` and "append" here.
                    let mut targets = Vec::new();
                    for entry in value.as_array().expect("array checked") {
                        let reference = if let Some(reference) =
                            entry.get("ref").and_then(serde_json::Value::as_str)
                        {
                            reference
                        } else if let Some(reference) = entry.as_str() {
                            reference
                        } else {
                            bail!("{key} entries must be qnames or {{\"ref\": qname}}");
                        };
                        targets.push(serde_json::Value::String(entry_reference(reference)?));
                    }
                    apply_json_field(repo, qname, key, &serde_json::Value::Array(targets))?;
                    continue;
                }
                _ => {}
            }
        }
        apply_json_field(repo, qname, key, value)?;
    }
    if has_properties {
        merge_interaction_properties(repo, qname, properties)?;
    }
    Ok(())
}

fn entry_reference(value: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("reference qname must not be empty");
    }
    Ok(trimmed.to_owned())
}

fn apply_batch_user_fields(
    repo: &Repository,
    qname: &str,
    object: &serde_json::Value,
) -> Result<()> {
    for field in ["age", "occupation"] {
        if let Some(value) = object.get(field).and_then(|value| value.as_str()) {
            repo.set_scalar(qname, field, value)?;
        }
    }
    if let Some(priority) = object.get("priority") {
        let priority = priority
            .as_str()
            .map(str::to_owned)
            .or_else(|| priority.as_u64().map(|value| value.to_string()))
            .context("batch priority must be a name or number")?;
        let value = normalize_scalar_value("priority", &priority)?;
        repo.set_scalar(qname, "priority", &value)?;
    }
    for field in ["situations", "hobbies", "needs"] {
        if let Some(values) = object.get(field).and_then(|value| value.as_array()) {
            for value in values {
                if let Some(value) = value.as_str() {
                    repo.doc_list_item_add(qname, field, value)?;
                }
            }
        }
    }
    if let Some(stories) = object.get("stories").and_then(|value| value.as_array()) {
        let stories = stories
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        if !stories.is_empty() {
            repo.set_refs(qname, "stories", &stories)?;
        }
    }
    Ok(())
}

fn apply_batch_function_fields(
    repo: &Repository,
    qname: &str,
    object: &serde_json::Value,
) -> Result<()> {
    for field in ["preconditions", "inputs", "outputs", "effects"] {
        if let Some(values) = object.get(field).and_then(|value| value.as_array()) {
            let values = values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            replace_document_list(repo, qname, field, &values)?;
        }
    }
    Ok(())
}

fn print_snapshot_changes(repo: &Repository, old: &Snapshot, new: &Snapshot) -> Result<()> {
    for change in snapshot_changes(old, new) {
        println!("  {} {}", change.status, repo.resolve(change.qname)?);
    }
    Ok(())
}

fn diff(repo: &Repository, staged: bool, reference: Option<&str>) -> Result<()> {
    if staged && reference.is_some() {
        bail!("--staged and --ref cannot be combined");
    }
    let head = repo.head_snapshot()?;
    let index = repo.index_snapshot()?;
    let worktree = repo.worktree_snapshot()?;
    let reference_snapshot = reference
        .map(|reference| {
            let commit = resolve_commit_ref(repo, reference)?;
            Ok::<_, anyhow::Error>(Snapshot::from_entries(repo.read_commit(commit)?.objects))
        })
        .transpose()?;
    let (old, new, old_label, new_label): (&Snapshot, &Snapshot, &str, &str) =
        if let Some(snapshot) = reference_snapshot.as_ref() {
            (
                snapshot,
                worktree.as_ref(),
                reference.unwrap_or("ref"),
                "worktree",
            )
        } else if staged {
            (&head, index.as_ref(), "HEAD", "index")
        } else {
            (index.as_ref(), worktree.as_ref(), "index", "worktree")
        };
    println!("--- {old_label}");
    println!("+++ {new_label}");
    for change in snapshot_changes(old, new) {
        println!("{} {}", change.status, repo.resolve(change.qname)?);
        if let (Some(old_hash), Some(new_hash)) = (change.old, change.new) {
            let old_object = repo.read(old_hash)?;
            let new_object = repo.read(new_hash)?;
            if let (Object::DocumentText(old_text), Object::DocumentText(new_text)) =
                (&old_object, &new_object)
            {
                println!("  - {}", old_text.content());
                println!("  + {}", new_text.content());
                continue;
            }
            println!(
                "  old {} ({}), new {} ({})",
                old_hash.to_hex(),
                object_kind_label(&old_object),
                new_hash.to_hex(),
                object_kind_label(&new_object)
            );
        }
    }
    Ok(())
}

fn print_design_fields(
    repo: &Repository,
    fields: &[(&str, arche_core::repo::DocFieldValue)],
) -> Result<()> {
    use arche_core::repo::DocFieldValue;
    for (name, value) in fields {
        match value {
            DocFieldValue::Ref(hash) => {
                if hash.is_zero() {
                    continue;
                }
                let object = repo.read(*hash)?;
                if let Object::DocumentText(text) = object {
                    println!("{name}: {}", text.content());
                    continue;
                }
                println!("{name}: {}", repo.resolve(object.qname())?);
            }
            DocFieldValue::Texts(values) => {
                if values.is_empty() {
                    continue;
                }
                println!("{name}: {}", values.join("、"));
            }
            DocFieldValue::Paragraphs(values) => {
                if values.is_empty() {
                    continue;
                }
                println!("{name}: {}", values.items().join("\n"));
            }
            DocFieldValue::Topics(values) => {
                if values.is_empty() {
                    continue;
                }
                println!("{name}:");
                for topic in values.items() {
                    println!("  {}: {}", topic.title(), topic.body().items().join(" "));
                    if let Some(image) = topic.image() {
                        println!("    image: {}", repo.resolve(repo.read(image)?.qname())?);
                    }
                }
            }
        }
    }
    Ok(())
}

trait PrintableRef: Copy {
    fn is_empty_ref(self) -> bool;
    fn printable(self, repo: &Repository) -> Result<String>;
}

impl PrintableRef for arche_core::SymbolHash {
    fn is_empty_ref(self) -> bool {
        self.0.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        repo.resolve(self)
    }
}

impl PrintableRef for arche_core::ObjectHash {
    fn is_empty_ref(self) -> bool {
        self.0.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        repo.resolve(repo.read(self)?.qname())
    }
}

impl PrintableRef for arche_core::Hash32 {
    fn is_empty_ref(self) -> bool {
        self.is_zero()
    }

    fn printable(self, _repo: &Repository) -> Result<String> {
        Ok(self.to_hex())
    }
}

impl PrintableRef for arche_core::StringRef {
    fn is_empty_ref(self) -> bool {
        self.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        repo.resolve(self)
    }
}

impl PrintableRef for arche_core::ObjectRef {
    fn is_empty_ref(self) -> bool {
        self.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        repo.resolve(repo.read(self.get())?.qname())
    }
}

impl PrintableRef for arche_core::SourcePath {
    fn is_empty_ref(self) -> bool {
        self.path.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        repo.resolve(self.path)
    }
}

impl PrintableRef for arche_core::SourceSpan {
    fn is_empty_ref(self) -> bool {
        self.path.is_zero()
    }

    fn printable(self, repo: &Repository) -> Result<String> {
        Ok(format!(
            "{}:{}-{}",
            repo.resolve(self.path)?,
            self.start,
            self.end
        ))
    }
}

fn optional_symbol<T: PrintableRef>(repo: &Repository, value: T) -> Result<String> {
    if value.is_empty_ref() {
        Ok(String::from("-"))
    } else {
        value.printable(repo)
    }
}

fn print_symbol_list(
    repo: &Repository,
    label: &str,
    values: &[arche_core::SymbolHash],
) -> Result<()> {
    let values = values
        .iter()
        .map(|value| repo.resolve(*value))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    println!("{label}: {values}");
    Ok(())
}

fn print_object_list(
    repo: &Repository,
    label: &str,
    values: &[arche_core::ObjectHash],
) -> Result<()> {
    let values = values
        .iter()
        .map(|value| repo.resolve(repo.read(*value)?.qname()))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    println!("{label}: {values}");
    Ok(())
}

fn print_strings(label: &str, values: &[String]) {
    println!("{label}: {}", values.join(", "));
}
