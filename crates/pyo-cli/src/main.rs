//! `pyo`, the command line for Pyo: link a folder to a service, then
//! deploy, follow logs, manage its environment and roll back from a
//! terminal or CI. Settings live in pyo.jsonc (see config.rs).

mod agents;
mod api;
mod backup;
mod cloudflare;
mod cluster;
mod compose;
mod config;
mod db;
mod domain;
mod dotenv;
mod exec;
mod firewall;
mod import;
mod login;
mod observability;
mod pack;
mod registry;
mod sandbox;
mod service;
mod ui;
mod upgrade;
mod volume;

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "pyo",
    version,
    about = "Deploy and manage your Pyo services.",
    after_help = "First deploy: pyo login --url https://your-pyo, then pyo deploy in your app's folder.\nIn CI, set PYO_URL and PYO_API_KEY in place of pyo login.\nDocs: https://pyo.dev/docs/cli. For AI agents: https://pyo.dev/docs/ai-agents",
    propagate_version = true
)]
struct Cli {
    /// Your Pyo, e.g. https://pyo.example.com (default: the one you signed in to).
    #[arg(long, global = true, env = "PYO_URL", hide_env_values = true)]
    url: Option<String>,
    /// An API key, for CI (default: the one `pyo login` saved).
    // PYO_TOKEN, the old name, still works when PYO_API_KEY isn't set.
    #[arg(
        long,
        alias = "api-key",
        global = true,
        env = "PYO_API_KEY",
        hide_env_values = true
    )]
    token: Option<String>,
    /// Print the data as JSON and nothing else, for scripts and agents. Read commands only.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Which {
    /// The service: a name ("api", "shop/api") or id. Default: pyo.jsonc's.
    // Global: taken before or after a subcommand (`pyo env -s api set`,
    // `pyo env set -s api`).
    #[arg(long, short, global = true)]
    service: Option<String>,
}

/// `pyo volume attach`'s service, taken before or after the subcommand
/// like the others' `-s`.
#[derive(Args)]
struct AttachTo {
    /// The service to attach a volume to (pyo volume attach): "api", "shop/api" or an id.
    #[arg(long, short, global = true)]
    service: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in through the browser, or with --token for CI.
    Login {
        /// When the new API key expires.
        #[arg(long, default_value = "1y", value_parser = ["30d", "90d", "1y", "never"])]
        expires: String,
    },
    /// Forget this computer's sign-in.
    Logout,
    /// Who you're signed in as.
    Whoami,
    /// Whether observability (analytics, request logs, usage history) is on
    /// for this Pyo, or turn it on or off. Turning it is for the
    /// installation's admin, with a full-access key.
    ///
    /// With --team, the team's: whether its servers collect, whether they
    /// keep request logs, and what they keep of visitors' IP addresses and
    /// query strings. Changing those is for the team's owners and admins.
    Observability {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// Show or change this team's settings (slug or id) instead of the installation's.
        #[arg(long)]
        team: Option<String>,
        /// Whether the team's servers keep its request logs.
        #[arg(long, value_parser = ["on", "off"], requires = "team")]
        request_logs: Option<String>,
        /// What the team keeps of visitors' IP addresses, up to the installation's limit.
        #[arg(long, value_parser = ["none", "anonymized", "full", "default"], requires = "team")]
        ip: Option<String>,
        /// What the team keeps of query strings, up to the installation's limit.
        #[arg(long, value_parser = ["keep", "names", "none", "default"], requires = "team")]
        query_strings: Option<String>,
    },
    /// Link this folder to a service (writes pyo.jsonc).
    Link {
        /// "api", "shop/api" or "team/shop/api". Without it, pick from a list.
        service: Option<String>,
    },
    /// Set up AI coding agents in this folder to use Pyo.
    ///
    /// Writes a Pyo section in AGENTS.md (or CLAUDE.md when that's the
    /// only one) and the Pyo MCP server in the clients' project config.
    /// Shows the changes and asks first. Running it again replaces only
    /// the Pyo section.
    Agents {
        /// The MCP clients to set up, split by commas. Without it, pick from a list.
        #[arg(long = "client", value_delimiter = ',', value_name = "CLIENT")]
        clients: Vec<agents::Client>,
        /// Write without asking.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Show what would change, and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply pyo.jsonc and deploy, then follow it to the end.
    ///
    /// A service built from a folder gets this folder, packed and uploaded
    /// (.gitignore and .pyoignore apply). In a folder no service is linked
    /// to, it makes one and links it. With -f, deploy a Docker Compose file
    /// instead: the first time it makes a project of it, and after that it
    /// changes only what the file says differently.
    Deploy {
        #[command(flatten)]
        which: Which,
        /// Start it and exit, without following it.
        #[arg(long)]
        detach: bool,
        /// Send this folder, also for a service built from Git.
        #[arg(long, conflicts_with = "file")]
        local: bool,
        /// Send .env files too (they're left out by default).
        #[arg(long, conflicts_with = "file")]
        include_env: bool,
        /// A new service's name. Defaults to the folder's.
        #[arg(long, conflicts_with = "file")]
        name: Option<String>,
        /// A new service's project (name or id), made when there's none by
        /// that name. With -f, the project the file goes to.
        #[arg(long)]
        project: Option<String>,
        /// A Docker Compose file to deploy as a project (a .env next to it
        /// is read too).
        #[arg(long, short = 'f')]
        file: Option<std::path::PathBuf>,
        /// With -f: show what would change, and change nothing.
        #[arg(long, requires = "file")]
        dry_run: bool,
        /// With -f: also delete the services made from the file that are no
        /// longer in it. Their volumes are kept.
        #[arg(long, requires = "file")]
        prune: bool,
        /// The team of a new service or Compose import (slug or id). Defaults to your first team.
        #[arg(long)]
        team: Option<String>,
        /// The cluster to run it on (name or id). Defaults to the team's default cluster.
        #[arg(long)]
        cluster: Option<String>,
        /// Don't ask: deploy the Compose file (and delete with --prune), or
        /// go ahead with a very large replica change.
        #[arg(long, short = 'y')]
        yes: bool,
        /// For a service that runs an image: deploy this tag (v1.2.3) or
        /// digest (sha256:…) of its image, and keep it as the service's.
        #[arg(long = "ref", value_name = "TAG|DIGEST", conflicts_with_all = ["file", "local", "include_env", "name"])]
        reference: Option<String>,
    },
    /// The service's state, live version and domains.
    Status {
        #[command(flatten)]
        which: Which,
    },
    /// The service's logs, from every replica.
    Logs {
        #[command(flatten)]
        which: Which,
        /// Keep printing new lines.
        #[arg(long, short)]
        follow: bool,
        /// Only lines since then: 30s, 10m, 2h or 1d.
        #[arg(long)]
        since: Option<String>,
        /// One replica, by its name as the lines show it.
        #[arg(long)]
        replica: Option<String>,
        /// The latest deployment's build and deploy log instead.
        #[arg(long, conflicts_with_all = ["since", "replica"])]
        build: bool,
    },
    /// Environment variables.
    Env {
        #[command(subcommand)]
        command: Option<EnvCommand>,
        #[command(flatten)]
        which: Which,
    },
    /// Put back the previous version (or a deployment by id).
    Rollback {
        /// A deployment id. Defaults to the previous version.
        deployment: Option<String>,
        #[command(flatten)]
        which: Which,
    },
    /// Restart the service, one replica at a time.
    Restart {
        #[command(flatten)]
        which: Which,
    },
    /// Where the service runs: any server, or only the servers and tags
    /// given. It moves over right away, without a redeploy. Without
    /// options, shows where it runs now.
    Place {
        #[command(flatten)]
        which: Which,
        /// A server to run on, by name (repeatable).
        #[arg(long = "server")]
        servers: Vec<String>,
        /// Run on every server with this tag, tagged now or later (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Run on any server.
        #[arg(long, conflicts_with_all = ["servers", "tags"])]
        any: bool,
    },
    /// Show or choose the server a service's outbound traffic leaves from,
    /// so what it calls sees that server's IP address. A change takes a few
    /// seconds, without a redeploy. While neither that server nor the backup
    /// can be reached, outbound traffic stops, and never leaves from
    /// another server. Without options, shows how it leaves now.
    Outbound {
        #[command(flatten)]
        which: Which,
        /// The server it leaves from, by name.
        #[arg(long)]
        server: Option<String>,
        /// The server that takes over while that one can't be reached.
        #[arg(long, requires = "server")]
        backup: Option<String>,
        /// Leave from each replica's own server again.
        #[arg(long, conflicts_with_all = ["server", "backup"])]
        off: bool,
    },
    /// How many replicas the service runs. It changes right away, without
    /// a redeploy, and in pyo.jsonc too. Without a number, shows how many
    /// run now and where.
    Scale {
        /// The number of replicas, 1 or more.
        #[arg(value_parser = clap::value_parser!(u32).range(1..=i32::MAX as i64))]
        replicas: Option<u32>,
        #[command(flatten)]
        which: Which,
        /// Don't ask: go ahead with a very large change.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// A shell in the service, or one command: pyo exec -- <command>.
    ///
    /// A command runs as it is, without a shell (use sh -c for one). It
    /// gets a terminal when stdin and stdout are one, else its output and
    /// errors stay apart, piped input goes to it, and pyo exits with its
    /// exit code.
    Exec {
        #[command(flatten)]
        which: Which,
        /// A replica name. Defaults to any ready replica.
        #[arg(long)]
        replica: Option<String>,
        /// bash, sh, zsh or ash. Defaults to whichever the service has.
        #[arg(long, conflicts_with = "command")]
        shell: Option<String>,
        /// Give the command a terminal.
        #[arg(short = 't', long = "tty", conflicts_with = "no_tty")]
        tty: bool,
        /// Never give the command a terminal.
        #[arg(short = 'T', long = "no-tty")]
        no_tty: bool,
        /// Send stdin to the command even from a terminal (end it with Ctrl-D).
        #[arg(short = 'i', long = "interactive")]
        interactive: bool,
        /// The command and its arguments, after --.
        #[arg(last = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Open the service on the dashboard.
    Open {
        #[command(flatten)]
        which: Which,
    },
    /// Pyo registry, for the team's own images.
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },
    /// Sandboxes: isolated machines on your sandbox servers. exec, shell and
    /// cp reach the sandbox's server directly over your tailnet, or through
    /// Pyo when the server has no Tailscale.
    Sandbox {
        #[command(subcommand)]
        command: sandbox::Command,
        /// The team (slug or id). Defaults to your first team.
        #[arg(long, global = true)]
        team: Option<String>,
    },
    /// Built-in databases.
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
    /// Volumes: their backups, restoring and growing them, attaching them.
    Volume {
        #[command(subcommand)]
        command: VolumeCommand,
        #[command(flatten)]
        to: AttachTo,
    },
    /// The service's domains.
    Domain {
        #[command(subcommand)]
        command: DomainCommand,
        #[command(flatten)]
        which: Which,
    },
    /// The team's Cloudflare account: Pyo creates DNS records for domains in
    /// its zones. Owners and admins connect it.
    Cloudflare {
        #[command(subcommand)]
        command: CloudflareCommand,
        /// The team (slug or id). Defaults to your first team.
        #[arg(long, global = true)]
        team: Option<String>,
    },
    /// A cluster's settings: its traffic paths.
    Cluster {
        #[command(subcommand)]
        command: ClusterCommand,
        /// The team (slug or id). Defaults to your first team.
        #[arg(long, global = true)]
        team: Option<String>,
    },
    /// Who may reach the service: its firewall rules, and a CDN in front.
    Firewall {
        #[command(subcommand)]
        command: FirewallCommand,
        #[command(flatten)]
        which: Which,
    },
    /// Bring services over from Coolify, Dokploy, Railway or Vercel: see
    /// what they become, then import them. Owners and admins.
    Import {
        /// The platform: coolify, dokploy, railway or vercel.
        #[arg(value_parser = ["coolify", "dokploy", "railway", "vercel"])]
        platform: String,
        /// Its address, e.g. https://coolify.example.com. Not for Railway or Vercel.
        #[arg(long, required_if_eq_any = [("platform", "coolify"), ("platform", "dokploy")])]
        from: Option<String>,
        /// Its API token (Coolify's with read and read:sensitive, a Railway account, workspace or project token, a Vercel token). Used for this import only.
        #[arg(long, env = "PYO_IMPORT_TOKEN", hide_env_values = true)]
        source_token: String,
        /// Vercel only: the team to read (its slug or id). The token's own scope by default.
        #[arg(long)]
        source_team: Option<String>,
        /// The team to import into (slug or id). Defaults to your first team.
        #[arg(long)]
        team: Option<String>,
        /// The cluster to run it on (name or id). Defaults to the team's default cluster.
        #[arg(long)]
        cluster: Option<String>,
        /// Deploy the services once they're made.
        #[arg(long)]
        deploy: bool,
        /// Import without asking.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Backups of volumes and databases.
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
        #[command(flatten)]
        which: Which,
    },
    /// The CLI's version, like --version.
    #[command(disable_version_flag = true)]
    Version,
    /// Update the CLI to the latest release.
    ///
    /// Once a day, the CLI looks for a new release and says when one is
    /// out. PYO_NO_UPDATE_CHECK=1 turns that off.
    #[command(disable_version_flag = true)]
    Upgrade {
        /// A release instead of the latest, e.g. 0.3.0.
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
enum DomainCommand {
    /// The service's domains and their status.
    List,
    /// Serve the service on a hostname, or on a path of one. It applies without a redeploy.
    Add {
        /// e.g. app.example.com, or app.example.com/api for a path.
        #[arg(required_unless_present = "free", conflicts_with = "free")]
        hostname: Option<String>,
        /// Only this path of the hostname, like /api. Other services of the team can serve its other paths.
        #[arg(long, conflicts_with = "redirect_to")]
        path: Option<String>,
        /// Send /api/x to the service as /x.
        #[arg(long)]
        strip_prefix: bool,
        /// A free nip.io domain instead, or a tunnel domain in tunnel mode (no DNS record needed).
        #[arg(long)]
        free: bool,
        /// The HTTP port to route to, by name or number (default: the first).
        #[arg(long)]
        port: Option<String>,
        /// Wait until it's live.
        #[arg(long)]
        wait: bool,
        /// Don't create the DNS record in Cloudflare, even when a connected zone covers it.
        #[arg(long)]
        no_cloudflare: bool,
        /// Proxied by Cloudflare (once its certificate is issued).
        #[arg(long, conflicts_with = "no_cloudflare")]
        proxied: bool,
        /// Only redirect it, like www.example.com to example.com. No port.
        #[arg(long, value_name = "HOST[/PATH]", conflicts_with_all = ["free", "port"])]
        redirect_to: Option<String>,
        /// The redirect's status: 301 (default) or 302.
        #[arg(long, requires = "redirect_to", value_parser = ["301", "302"])]
        status: Option<String>,
    },
    /// Redirect a domain, or a path of it, to another hostname or path.
    /// The query is kept. Live without a redeploy.
    Redirect {
        /// What to redirect: www.example.com, or example.com/old.
        from: String,
        /// Where to: example.com, example.com/new or /new.
        #[arg(long, required_unless_present = "remove")]
        to: Option<String>,
        /// 301 (default) or 302.
        #[arg(long, value_parser = ["301", "302"])]
        status: Option<String>,
        /// Send every request to the target path itself, not the rest of its path.
        #[arg(long)]
        no_keep_path: bool,
        /// Remove the redirect.
        #[arg(long, conflicts_with_all = ["to", "status", "no_keep_path"])]
        remove: bool,
    },
    /// Header rules of a domain: headers to set or remove on its responses,
    /// or with --request on requests to the service. Without changes, lists them.
    Header {
        /// e.g. example.com.
        hostname: String,
        /// "Name: value". Repeat for more.
        #[arg(long, value_name = "NAME: VALUE")]
        set: Vec<String>,
        /// A header to remove. Repeat for more.
        #[arg(long, value_name = "NAME")]
        remove: Vec<String>,
        /// On requests to the service instead of responses.
        #[arg(long)]
        request: bool,
        /// Stop setting or removing these headers (by name).
        #[arg(long, value_name = "NAME")]
        unset: Vec<String>,
    },
    /// Stop serving the service on a hostname. Deletes the DNS record Pyo made for it in Cloudflare.
    Remove {
        /// e.g. app.example.com, or app.example.com/api for a path.
        hostname: String,
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Keep the DNS record Pyo made in Cloudflare.
        #[arg(long)]
        keep_dns_record: bool,
    },
    /// Serve a domain through the cluster's Cloudflare Tunnel, or move it back.
    Tunnel {
        /// e.g. app.example.com.
        hostname: String,
        /// Replace the records in the way. Owners and admins.
        #[arg(long)]
        replace: bool,
        /// Move it back from the tunnel. Not for a name under the tunnel's default domain.
        #[arg(long, conflicts_with = "replace")]
        back: bool,
        /// Moving back: don't put back the records the tunnel replaced.
        #[arg(long, requires = "back")]
        no_restore: bool,
        /// Finish now: close the direct path without waiting for Cloudflare. Visitors it still sends the old way get 404. Owners and admins.
        #[arg(long, conflicts_with_all = ["back", "replace"])]
        finish: bool,
    },
    /// Create a domain's DNS record in Cloudflare, or try again. Never overwrites a record.
    Dns {
        /// e.g. app.example.com.
        hostname: String,
        /// Proxied by Cloudflare (once its certificate is issued).
        #[arg(long)]
        proxied: bool,
        /// Replace the records in the way. Owners and admins.
        #[arg(long)]
        replace: bool,
    },
}

#[derive(Subcommand)]
enum ClusterCommand {
    /// Show or turn the cluster's traffic paths on and off: public ports 80
    /// and 443, Cloudflare Tunnel and websites on the tailnet. Turning one
    /// off that domains use lists them first. Owners and admins.
    Paths {
        /// The cluster, by name or id.
        cluster: String,
        /// Ports 80 and 443 on the servers: on or off.
        #[arg(long)]
        public: Option<String>,
        /// Cloudflare Tunnel: on or off. Off removes it at Cloudflare.
        #[arg(long)]
        tunnel: Option<String>,
        /// Websites on the tailnet: on or off. Servers stay on the tailnet.
        #[arg(long)]
        tailnet: Option<String>,
        /// TCP and UDP ports on the servers while public ports are off: on or off.
        #[arg(long)]
        ports: Option<String>,
        /// Turning public ports off: move domains in the tunnel's Cloudflare
        /// account to the tunnel first (on by default): on or off.
        #[arg(long)]
        move_to_tunnel: Option<String>,
        /// Turning the tunnel off: put back the records it replaced (on by
        /// default): on or off.
        #[arg(long)]
        restore_records: Option<String>,
        /// Go ahead when domains move or stop.
        #[arg(long, short)]
        yes: bool,
    },
    /// Show or change the cluster's gateway: HTTP/3, compression, the TLS
    /// minimum and the timeout defaults for services without their own.
    /// HTTP/3 and the TLS minimum drop open connections once. Owners and
    /// admins.
    Gateway {
        /// The cluster, by name or id.
        cluster: String,
        /// HTTP/3 on UDP port 443: on or off. Needs public ports, and UDP 443
        /// open in the servers' firewall.
        #[arg(long)]
        http3: Option<String>,
        /// Zstd, Brotli and Gzip on services' HTTPS domains: on or off.
        #[arg(long)]
        compression: Option<String>,
        /// The oldest TLS version HTTPS accepts: 1.2 or 1.3.
        #[arg(long)]
        tls_min: Option<String>,
        /// Seconds a request may take, 1 to 3600, or 0 for no limit.
        #[arg(long)]
        request_timeout: Option<u32>,
        /// Seconds a WebSocket or stream may stay quiet, 60 to 86400.
        #[arg(long)]
        idle_timeout: Option<u32>,
        /// Go ahead when open connections drop.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum CloudflareCommand {
    /// Connect Cloudflare, or replace its token. The token needs Zone:Read and DNS:Edit.
    Connect {
        /// A file with the token, or - for stdin. Or set CLOUDFLARE_API_TOKEN.
        #[arg(long)]
        token_file: Option<String>,
        /// The token, from the environment.
        #[arg(
            long = "from-env",
            env = "CLOUDFLARE_API_TOKEN",
            hide_env_values = true,
            hide = true
        )]
        env_token: Option<String>,
    },
    /// Check the token: the zones it covers and what it's missing.
    Test,
    /// The zones Pyo can create records in.
    Zones,
    /// Forget the token. Records Pyo made stay in Cloudflare.
    Remove {
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// A cluster's Cloudflare Tunnel: websites through Cloudflare, no open ports.
    Tunnel {
        #[command(subcommand)]
        command: TunnelCommand,
    },
}

#[derive(Subcommand)]
enum TunnelCommand {
    /// The tunnel, its connectors and its domains.
    Status {
        /// The cluster, by name or id (default: the team's).
        #[arg(long)]
        cluster: Option<String>,
    },
    /// Take the cluster's websites through Cloudflare Tunnel. Owners and admins.
    On {
        #[arg(long)]
        cluster: Option<String>,
        /// A zone (like example.com): services get names under it.
        #[arg(long)]
        default_domain: Option<String>,
        /// The Cloudflare account, when the token's zones are in more than one.
        #[arg(long)]
        account: Option<String>,
        /// Don't keep public TCP and UDP ports on the servers.
        #[arg(long)]
        no_public_ports: bool,
    },
    /// Take websites on public ports or Tailscale only again. The tunnel stays until removed.
    Off {
        #[arg(long)]
        cluster: Option<String>,
        /// "public" or "tailscale".
        #[arg(long, default_value = "public")]
        to: String,
    },
    /// Remove the tunnel, its records and its connector. Owners and admins.
    Remove {
        #[arg(long)]
        cluster: Option<String>,
        /// Leave the records the tunnel replaced out (they're put back by default).
        #[arg(long)]
        keep_records: bool,
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// A new token and certificate for the tunnel. Owners and admins.
    Rotate {
        #[arg(long)]
        cluster: Option<String>,
    },
}

#[derive(Subcommand)]
enum FirewallCommand {
    /// The rules, in the order they're checked.
    List,
    /// Add a rule at the end.
    ///
    /// Values: IP addresses and ranges, two-letter country codes, or
    /// presets: cloudflare, fastly, bunny, cloudfront (a CDN's current
    /// ranges), tailnet, private. None: any client.
    Add {
        /// allow, block or rate-limit.
        action: String,
        /// The values to match.
        values: Vec<String>,
        /// Match clients not in the values instead.
        #[arg(long)]
        not: bool,
        /// A rate limit's requests from each client address.
        #[arg(long)]
        requests: Option<u32>,
        /// A rate limit's window: second or minute.
        #[arg(long, value_parser = ["second", "minute"])]
        per: Option<String>,
        /// A name for it.
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a rule, by its number in the list or its id.
    Remove {
        rule: String,
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Put the service's websites behind a CDN, or "off".
    ///
    /// Behind Cloudflare, only Cloudflare reaches them, and rules, rate
    /// limits and analytics see the visitor it forwards.
    Behind {
        #[arg(value_parser = ["cloudflare", "off"])]
        cdn: String,
    },
}

#[derive(Subcommand)]
enum BackupCommand {
    /// Back up a volume or database now.
    ///
    /// Without --volume or --db: the service's volume, when it has one.
    Now {
        /// The volume: an id, "name" or "project/name".
        #[arg(long, conflicts_with = "db")]
        volume: Option<String>,
        /// The database: its name or id.
        #[arg(long)]
        db: Option<String>,
        /// Wait until it's done.
        #[arg(long)]
        wait: bool,
    },
}

#[derive(Subcommand)]
enum VolumeCommand {
    /// Your teams' volumes.
    List,
    /// A volume's backups, newest first.
    Snapshots {
        /// The volume: an id, "name" or "project/name".
        volume: String,
    },
    /// Replace a volume's data with one of its backups. Its service is
    /// stopped while it runs and started again after.
    Restore {
        volume: String,
        /// A snapshot id (see `pyo volume snapshots`). Without it, pick from a list.
        snapshot: Option<String>,
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Start it and exit, without following it.
        #[arg(long)]
        detach: bool,
    },
    /// Delete one of a volume's backups for good. Owners and admins.
    DeleteBackup {
        volume: String,
        /// A snapshot id (see `pyo volume snapshots`). Without it, pick from a list.
        snapshot: Option<String>,
        /// Don't ask to confirm.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Grow a volume (it never shrinks), where its storage class can.
    Resize {
        volume: String,
        /// The new size in GB.
        size: i64,
    },
    /// Attach a detached volume to a service on its cluster. For a service in
    /// another project, the volume moves there first.
    Attach {
        volume: String,
        /// The folder in the service (default: where it was, or /data).
        #[arg(long)]
        path: Option<String>,
        /// Start a move and exit, without following it.
        #[arg(long)]
        detach: bool,
    },
}

#[derive(Subcommand)]
enum DbCommand {
    /// Copy a Postgres or MySQL database, or a dump file, into an empty
    /// database, and follow it. Owners and admins.
    Import {
        /// The database to import into: its name or id.
        database: String,
        /// The database to copy, as a URL: postgres://user:password@host:5432/db
        /// or mysql://… (it must be reachable from the cluster).
        /// PYO_IMPORT_URL keeps the password out of your shell's history.
        #[arg(
            long,
            value_name = "URL",
            env = "PYO_IMPORT_URL",
            hide_env_values = true,
            conflicts_with = "file"
        )]
        from: Option<String>,
        /// A dump instead: .sql, .sql.gz, or a Postgres .dump (pg_dump -Fc).
        #[arg(long, short = 'f')]
        file: Option<std::path::PathBuf>,
        /// Run the last failed import again, from the same source.
        #[arg(long, conflicts_with_all = ["from", "file"])]
        retry: bool,
        /// The team (slug or id), when more than one has a database by that name.
        #[arg(long)]
        team: Option<String>,
        /// Start it and exit, without following it.
        #[arg(long)]
        detach: bool,
    },
    /// Restart a database while it runs. With replicas they restart first,
    /// then the primary hands over. Owners and admins.
    Restart {
        /// The database: its name or id.
        database: String,
        /// The team (slug or id), when more than one has a database by that name.
        #[arg(long)]
        team: Option<String>,
    },
}

#[derive(Subcommand)]
enum RegistryCommand {
    /// Log Docker in with a new 30-day token, to push <team>/<project>/<service>
    /// images. Only works from a device on Pyo's tailnet.
    Login {
        /// The team (slug or id). Defaults to your first team.
        #[arg(long)]
        team: Option<String>,
        /// A token that can only pull.
        #[arg(long)]
        pull_only: bool,
    },
}

#[derive(Subcommand)]
enum EnvCommand {
    /// List variables (secrets stay hidden).
    List,
    /// Set KEY=value pairs.
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        pairs: Vec<String>,
        /// Store them as secrets: encrypted, never shown again.
        #[arg(long)]
        secret: bool,
        /// Deploy right away.
        #[arg(long)]
        deploy: bool,
    },
    /// Remove variables.
    Unset {
        #[arg(required = true, value_name = "KEY")]
        keys: Vec<String>,
        /// Deploy right away.
        #[arg(long)]
        deploy: bool,
    },
    /// Set the variables of a .env file.
    ///
    /// New keys are variables unless marked secret. A secret that's
    /// overwritten stays a secret. In a terminal, you're asked about keys
    /// that are already set. Elsewhere, pass --overwrite or --skip-existing.
    Push {
        #[arg(default_value = ".env")]
        file: String,
        /// Overwrite keys that are set already.
        #[arg(long, conflicts_with = "skip_existing")]
        overwrite: bool,
        /// Keep keys that are set already.
        #[arg(long)]
        skip_existing: bool,
        /// Make this key a secret (repeatable).
        #[arg(long, value_name = "KEY")]
        secret: Vec<String>,
        /// Make every key a secret.
        #[arg(long)]
        secrets: bool,
        /// Show what would change, without saving.
        #[arg(long)]
        dry_run: bool,
        /// Deploy right away.
        #[arg(long)]
        deploy: bool,
    },
    /// Write the variables to a .env file.
    ///
    /// Secrets are listed with an empty value, unless --secrets: owners and
    /// admins get their values.
    Pull {
        /// The file to write.
        #[arg(default_value = ".env", conflicts_with = "out")]
        file: String,
        /// The file to write, as an option.
        #[arg(long = "file", short = 'o', value_name = "FILE")]
        out: Option<String>,
        /// Overwrite the file.
        #[arg(long)]
        force: bool,
        /// Write secrets' values too. Owners and admins.
        #[arg(long)]
        secrets: bool,
    },
}

#[tokio::main]
async fn main() {
    // One TLS provider for the websockets and anything else that doesn't
    // pick its own: a build with ring next to aws-lc-rs can't guess one.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cli = Cli::parse();
    upgrade::remove_old();
    let check = match cli.command {
        Command::Upgrade { .. } => None,
        _ => upgrade::Check::start(),
    };
    let result = run(cli).await;
    // A command run with pyo exec: its own exit code, nothing more said.
    let code = match &result {
        Ok(()) => 0,
        Err(e) => match e.downcast_ref::<exec::Exited>() {
            Some(exec::Exited(c)) => *c,
            None => {
                eprintln!("{} {e:#}", ui::red("error:"));
                1
            }
        },
    };
    if let Some(check) = check {
        check.finish();
    }
    if code != 0 {
        std::process::exit(code);
    }
}

/// `--token` or PYO_API_KEY, else PYO_TOKEN (the old name). Blank is unset.
fn api_key(token: Option<String>, old: Option<String>) -> Option<String> {
    let set = |k: &String| !k.trim().is_empty();
    token.filter(set).or(old.filter(set))
}

/// The commands that print JSON with --json, as the error lists them.
const JSON_COMMANDS: &str = "whoami, status, logs, env list, domain list, firewall list, \
    volume list, volume snapshots, cloudflare zones, cloudflare tunnel status, and sandbox \
    create, ls, get, token, ports ls, servers ls and templates ls";

/// Whether `--json` works with this command: it reads data and prints it.
fn takes_json(c: &Command) -> bool {
    use sandbox::{Command as S, PortsCommand, ServersCommand, TemplatesCommand};
    match c {
        Command::Whoami | Command::Status { .. } | Command::Logs { .. } => true,
        Command::Env { command, .. } => matches!(command, None | Some(EnvCommand::List)),
        Command::Domain { command, .. } => matches!(command, DomainCommand::List),
        Command::Firewall { command, .. } => matches!(command, FirewallCommand::List),
        Command::Volume { command, .. } => {
            matches!(command, VolumeCommand::List | VolumeCommand::Snapshots { .. })
        }
        Command::Cloudflare { command, .. } => matches!(
            command,
            CloudflareCommand::Zones
                | CloudflareCommand::Tunnel {
                    command: TunnelCommand::Status { .. }
                }
        ),
        Command::Sandbox { command, .. } => matches!(
            command,
            S::Create { .. }
                | S::Ls { .. }
                | S::Get { .. }
                | S::Token { .. }
                | S::Ports {
                    command: PortsCommand::Ls { .. }
                }
                | S::Servers {
                    command: ServersCommand::Ls
                }
                | S::Templates {
                    command: TemplatesCommand::Ls
                }
        ),
        _ => false,
    }
}

async fn run(mut cli: Cli) -> anyhow::Result<()> {
    cli.token = api_key(cli.token.take(), std::env::var("PYO_TOKEN").ok());
    let (url, token) = (cli.url.as_deref(), cli.token.as_deref());
    let json = cli.json;
    if json && !takes_json(&cli.command) {
        anyhow::bail!("This command doesn't print JSON. --json works with {JSON_COMMANDS}.");
    }
    match cli.command {
        Command::Login { expires } => {
            login::run(cli.url.clone(), cli.token.clone(), &expires).await
        }
        Command::Logout => {
            config::Credentials::clear()?;
            ui::ok("Signed out. Revoke the key under API keys if you won't use it again.");
            Ok(())
        }
        Command::Whoami => {
            let api = config::client(url, token)?;
            let me = api.me().await?;
            if json {
                return ui::print_json(&me);
            }
            println!(
                "{} {}",
                me["email"].as_str().unwrap_or(""),
                ui::dim(&format!("on {}", api.base))
            );
            Ok(())
        }
        Command::Observability { state, team: Some(team), request_logs, ip, query_strings } => {
            let api = config::client(url, token)?;
            observability::team(
                &api,
                &team,
                observability::Change { state, request_logs, ip, query_strings },
            )
            .await
        }
        Command::Observability { state, .. } => {
            let api = config::client(url, token)?;
            if let Some(state) = state {
                api.op(
                    "setObservability",
                    serde_json::json!({ "enabled": state == "on" }),
                )
                .await?;
            }
            let v = api.get("/api/v1/observability/settings").await?;
            let on = v["enabled"].as_bool().unwrap_or(true);
            println!("Observability is {}.", if on { "on" } else { "off" });
            if v["small"].as_bool() == Some(true) && on {
                println!(
                    "{}",
                    ui::dim("This server has under 3.5 GB of memory: turning it off saves memory.")
                );
            } else if v["small"].as_bool() == Some(false) && !on {
                println!("{}", ui::dim("This server now has at least 3.5 GB of memory, enough for it."));
            }
            Ok(())
        }
        Command::Link { service } => service::link(&config::client(url, token)?, service).await,
        Command::Agents {
            clients,
            yes,
            dry_run,
        } => agents::run(url, clients, yes, dry_run),
        Command::Deploy {
            file: Some(f),
            team,
            cluster,
            project,
            dry_run,
            prune,
            yes,
            ..
        } => {
            compose::deploy(
                &config::client(url, token)?,
                &f,
                compose::Opts {
                    team: team.as_deref(),
                    cluster: cluster.as_deref(),
                    project: project.as_deref(),
                    dry_run,
                    prune,
                    yes,
                },
            )
            .await
        }
        Command::Import {
            platform,
            from,
            source_token,
            source_team,
            team,
            cluster,
            deploy,
            yes,
        } => {
            import::run(
                &config::client(url, token)?,
                import::Args {
                    platform: &platform,
                    from: from.as_deref().unwrap_or(""),
                    token: &source_token,
                    source_team: source_team.as_deref(),
                    team: team.as_deref(),
                    cluster: cluster.as_deref(),
                    deploy,
                    yes,
                },
            )
            .await
        }
        Command::Deploy {
            which,
            detach,
            yes,
            local,
            include_env,
            name,
            project,
            team,
            cluster,
            reference,
            ..
        } => {
            service::deploy(
                &config::client(url, token)?,
                which.service.as_deref(),
                detach,
                yes,
                reference.as_deref(),
                service::Folder {
                    local,
                    with_env: include_env,
                    name,
                    project,
                    team,
                    cluster,
                },
            )
            .await
        }
        Command::Status { which } => {
            service::status(&config::client(url, token)?, which.service.as_deref(), json).await
        }
        Command::Logs {
            which,
            follow,
            since,
            replica,
            build,
        } => {
            service::logs(
                &config::client(url, token)?,
                which.service.as_deref(),
                service::LogsOpts {
                    follow,
                    since,
                    replica,
                    build,
                    json,
                },
            )
            .await
        }
        Command::Env { command, which } => {
            let api = config::client(url, token)?;
            let s = which.service.as_deref();
            match command.unwrap_or(EnvCommand::List) {
                EnvCommand::List => service::env_list(&api, s, json).await,
                EnvCommand::Set {
                    pairs,
                    secret,
                    deploy,
                } => service::env_set(&api, s, &pairs, secret, deploy).await,
                EnvCommand::Unset { keys, deploy } => {
                    service::env_unset(&api, s, &keys, deploy).await
                }
                EnvCommand::Push {
                    file,
                    overwrite,
                    skip_existing,
                    secret,
                    secrets,
                    dry_run,
                    deploy,
                } => {
                    let existing = if overwrite {
                        service::Existing::Overwrite
                    } else if skip_existing {
                        service::Existing::Skip
                    } else {
                        service::Existing::Ask
                    };
                    service::env_push(
                        &api,
                        s,
                        &file,
                        service::Push {
                            existing,
                            secret,
                            secrets,
                            dry_run,
                            deploy,
                        },
                    )
                    .await
                }
                EnvCommand::Pull {
                    file,
                    out,
                    force,
                    secrets,
                } => service::env_pull(&api, s, &out.unwrap_or(file), force, secrets).await,
            }
        }
        Command::Rollback { deployment, which } => {
            service::rollback(
                &config::client(url, token)?,
                which.service.as_deref(),
                deployment,
            )
            .await
        }
        Command::Restart { which } => {
            service::restart(&config::client(url, token)?, which.service.as_deref()).await
        }
        Command::Place {
            which,
            servers,
            tags,
            any,
        } => {
            service::place(
                &config::client(url, token)?,
                which.service.as_deref(),
                servers,
                tags,
                any,
            )
            .await
        }
        Command::Outbound {
            which,
            server,
            backup,
            off,
        } => {
            service::outbound(
                &config::client(url, token)?,
                which.service.as_deref(),
                server,
                backup,
                off,
            )
            .await
        }
        Command::Scale {
            replicas,
            which,
            yes,
        } => {
            service::scale(
                &config::client(url, token)?,
                which.service.as_deref(),
                replicas,
                yes,
            )
            .await
        }
        Command::Exec {
            which,
            replica,
            shell,
            tty,
            no_tty,
            interactive,
            command,
        } => {
            exec::run(
                &config::client(url, token)?,
                which.service.as_deref(),
                exec::Opts {
                    replica,
                    shell,
                    command,
                    tty: if tty {
                        Some(true)
                    } else if no_tty {
                        Some(false)
                    } else {
                        None
                    },
                    stdin: interactive,
                },
            )
            .await
        }
        Command::Open { which } => {
            service::open(&config::client(url, token)?, which.service.as_deref()).await
        }
        Command::Registry {
            command: RegistryCommand::Login { team, pull_only },
        } => registry::login(&config::client(url, token)?, team.as_deref(), pull_only).await,
        Command::Db {
            command:
                DbCommand::Import {
                    database,
                    from,
                    file,
                    retry,
                    team,
                    detach,
                },
        } => {
            db::import(
                &config::client(url, token)?,
                team.as_deref(),
                &database,
                from,
                file,
                retry,
                detach,
            )
            .await
        }
        Command::Db {
            command: DbCommand::Restart { database, team },
        } => db::restart(&config::client(url, token)?, team.as_deref(), &database).await,
        Command::Volume { command, to } => {
            let api = config::client(url, token)?;
            if to.service.is_some() && !matches!(command, VolumeCommand::Attach { .. }) {
                anyhow::bail!("-s/--service is for pyo volume attach.");
            }
            match command {
                VolumeCommand::List => volume::list(&api, json).await,
                VolumeCommand::Snapshots { volume } => {
                    volume::snapshots(&api, &volume, json).await
                }
                VolumeCommand::Restore {
                    volume,
                    snapshot,
                    yes,
                    detach,
                } => volume::restore(&api, &volume, snapshot, yes, detach).await,
                VolumeCommand::DeleteBackup {
                    volume,
                    snapshot,
                    yes,
                } => volume::delete_backup(&api, &volume, snapshot, yes).await,
                VolumeCommand::Resize { volume, size } => volume::resize(&api, &volume, size).await,
                VolumeCommand::Attach {
                    volume,
                    path,
                    detach,
                } => {
                    let service = to.service.ok_or_else(|| {
                        anyhow::anyhow!(
                            "Name the service: pyo volume attach {volume} -s <service>."
                        )
                    })?;
                    volume::attach(&api, &volume, &service, path, detach).await
                }
            }
        }
        Command::Firewall { command, which } => {
            let api = config::client(url, token)?;
            let s = which.service.as_deref();
            match command {
                FirewallCommand::List => firewall::list(&api, s, json).await,
                FirewallCommand::Add {
                    action,
                    values,
                    not,
                    requests,
                    per,
                    name,
                } => {
                    firewall::add(
                        &api,
                        s,
                        firewall::NewRule {
                            action,
                            not,
                            sources: values,
                            requests,
                            per,
                            name,
                        },
                    )
                    .await
                }
                FirewallCommand::Remove { rule, yes } => {
                    firewall::remove(&api, s, &rule, yes).await
                }
                FirewallCommand::Behind { cdn } => firewall::behind(&api, s, &cdn).await,
            }
        }
        Command::Domain { command, which } => {
            let api = config::client(url, token)?;
            let s = which.service.as_deref();
            match command {
                DomainCommand::List => domain::list(&api, s, json).await,
                DomainCommand::Add {
                    hostname,
                    path,
                    strip_prefix,
                    free,
                    port,
                    wait,
                    no_cloudflare,
                    proxied,
                    redirect_to,
                    status,
                } => {
                    let dns = domain::Dns {
                        cloudflare: !no_cloudflare,
                        proxied,
                    };
                    let redirect = match redirect_to {
                        Some(to) => Some(domain::redirect_to("/", &to, status.as_deref(), true)?),
                        None => None,
                    };
                    let route = domain::Route { path, strip_prefix };
                    domain::add(&api, s, hostname, free, port, wait, dns, redirect, route).await
                }
                DomainCommand::Redirect {
                    from,
                    to,
                    status,
                    no_keep_path,
                    remove,
                } => domain::redirect(&api, s, &from, to.as_deref(), status.as_deref(), !no_keep_path, remove).await,
                DomainCommand::Header {
                    hostname,
                    set,
                    remove,
                    request,
                    unset,
                } => domain::header(&api, s, &hostname, &set, &remove, &unset, request).await,
                DomainCommand::Remove {
                    hostname,
                    yes,
                    keep_dns_record,
                } => domain::remove(&api, s, &hostname, yes, keep_dns_record).await,
                DomainCommand::Dns {
                    hostname,
                    proxied,
                    replace,
                } => cloudflare::domain_dns(&api, s, &hostname, proxied, replace).await,
                DomainCommand::Tunnel {
                    hostname,
                    replace,
                    back,
                    no_restore,
                    finish,
                } => cloudflare::domain_tunnel(&api, s, &hostname, !back, replace, finish, !no_restore).await,
            }
        }
        Command::Cluster { command, team } => {
            let api = config::client(url, token)?;
            match command {
                ClusterCommand::Paths {
                    cluster,
                    public,
                    tunnel,
                    tailnet,
                    ports,
                    move_to_tunnel,
                    restore_records,
                    yes,
                } => {
                    let v = |o: Option<String>| o.as_deref().map(cluster::on_off).transpose();
                    let change = cluster::Change {
                        public: v(public)?,
                        tunnel: v(tunnel)?,
                        tailnet: v(tailnet)?,
                        ports: v(ports)?,
                        move_to_tunnel: v(move_to_tunnel)?,
                        restore_records: v(restore_records)?,
                    };
                    cluster::paths(&api, team.as_deref(), &cluster, change, yes).await
                }
                ClusterCommand::Gateway {
                    cluster,
                    http3,
                    compression,
                    tls_min,
                    request_timeout,
                    idle_timeout,
                    yes,
                } => {
                    let v = |o: Option<String>| o.as_deref().map(cluster::on_off).transpose();
                    let change = cluster::GatewayChange {
                        http3: v(http3)?,
                        compression: v(compression)?,
                        tls_min,
                        request_timeout,
                        idle_timeout,
                    };
                    cluster::gateway(&api, team.as_deref(), &cluster, change, yes).await
                }
            }
        }
        Command::Cloudflare { command, team } => {
            let api = config::client(url, token)?;
            let team = team.as_deref();
            match command {
                CloudflareCommand::Connect {
                    token_file,
                    env_token,
                } => cloudflare::connect(&api, team, token_file.as_deref(), env_token).await,
                CloudflareCommand::Test => cloudflare::test(&api, team).await,
                CloudflareCommand::Zones => cloudflare::zones(&api, team, json).await,
                CloudflareCommand::Remove { yes } => cloudflare::remove(&api, team, yes).await,
                CloudflareCommand::Tunnel { command } => match command {
                    TunnelCommand::Status { cluster } => {
                        cloudflare::tunnel_status(&api, team, cluster.as_deref(), json).await
                    }
                    TunnelCommand::On {
                        cluster,
                        default_domain,
                        account,
                        no_public_ports,
                    } => {
                        cloudflare::tunnel_on(
                            &api,
                            team,
                            cluster.as_deref(),
                            default_domain.as_deref(),
                            account.as_deref(),
                            !no_public_ports,
                        )
                        .await
                    }
                    TunnelCommand::Off { cluster, to } => {
                        cloudflare::tunnel_off(&api, team, cluster.as_deref(), &to).await
                    }
                    TunnelCommand::Remove {
                        cluster,
                        keep_records,
                        yes,
                    } => {
                        cloudflare::tunnel_remove(&api, team, cluster.as_deref(), !keep_records, yes)
                            .await
                    }
                    TunnelCommand::Rotate { cluster } => {
                        cloudflare::tunnel_rotate(&api, team, cluster.as_deref()).await
                    }
                },
            }
        }
        Command::Sandbox { command, team } => {
            sandbox::run(&config::client(url, token)?, team.as_deref(), command, json).await
        }
        Command::Version => {
            println!("pyo {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Upgrade { version } => upgrade::run(version).await,
        Command::Backup {
            command: BackupCommand::Now { volume, db, wait },
            which,
        } => {
            backup::now(
                &config::client(url, token)?,
                which.service.as_deref(),
                volume,
                db,
                wait,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn pyo_api_key_wins_over_pyo_token() {
        let s = |v: &str| Some(v.to_string());
        // --token or PYO_API_KEY first, PYO_TOKEN only as a fallback.
        assert_eq!(api_key(s("k"), s("t")), s("k"));
        assert_eq!(api_key(None, s("t")), s("t"));
        assert_eq!(api_key(s(" "), s("t")), s("t"));
        assert_eq!(api_key(None, s(" ")), None);
        assert_eq!(api_key(None, None), None);
    }

    #[test]
    fn the_key_is_documented_as_pyo_api_key() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("PYO_API_KEY"), "{help}");
        assert!(!help.contains("PYO_TOKEN"), "{help}");
        let cli = Cli::try_parse_from(["pyo", "--api-key", "k", "whoami"]).unwrap();
        assert_eq!(cli.token.as_deref(), Some("k"));
    }

    #[test]
    fn every_command_parses_and_has_help() {
        Cli::command().debug_assert();
        // The docs list every command from its help: each one has an about.
        fn walk(c: &clap::Command, path: &str) {
            for sub in c.get_subcommands().filter(|s| s.get_name() != "help") {
                let p = format!("{path} {}", sub.get_name());
                assert!(sub.get_about().is_some(), "{p} has no help line");
                walk(sub, &p);
            }
        }
        walk(&Cli::command(), "pyo");
    }

    #[test]
    fn new_commands_parse() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.command);
        let Ok(Command::Exec {
            command,
            tty,
            no_tty,
            ..
        }) = parse(&["pyo", "exec", "-s", "api", "-T", "--", "ls", "-la", "/app"])
        else {
            panic!("exec didn't parse");
        };
        assert_eq!(command, ["ls", "-la", "/app"]);
        assert!(no_tty && !tty);
        assert!(parse(&["pyo", "exec", "-t", "-T", "--", "ls"]).is_err());
        assert!(matches!(
            parse(&["pyo", "exec"]),
            Ok(Command::Exec { command, .. }) if command.is_empty()
        ));
        assert!(matches!(
            parse(&["pyo", "logs", "-f", "--since", "10m", "--replica", "x2kfp"]),
            Ok(Command::Logs {
                follow: true,
                since: Some(_),
                replica: Some(_),
                build: false,
                ..
            })
        ));
        assert!(parse(&["pyo", "logs", "--build", "--since", "1h"]).is_err());
        assert!(matches!(
            parse(&[
                "pyo",
                "deploy",
                "--local",
                "--name",
                "web",
                "--project",
                "shop"
            ]),
            Ok(Command::Deploy {
                local: true,
                name: Some(_),
                project: Some(_),
                ..
            })
        ));
        assert!(parse(&["pyo", "deploy", "--local", "-f", "compose.yml"]).is_err());
        assert!(matches!(
            parse(&[
                "pyo",
                "deploy",
                "-f",
                "compose.yml",
                "--project",
                "cloud",
                "--dry-run",
                "--prune",
                "-y"
            ]),
            Ok(Command::Deploy {
                file: Some(_),
                project: Some(_),
                dry_run: true,
                prune: true,
                yes: true,
                ..
            })
        ));
        assert!(matches!(
            parse(&["pyo", "deploy", "-s", "shop/web", "--ref", "v1.2.3"]),
            Ok(Command::Deploy { reference: Some(r), .. }) if r == "v1.2.3"
        ));
        // A reference is for an image: not with a folder or a Compose file.
        assert!(parse(&["pyo", "deploy", "--ref", "v1", "--local"]).is_err());
        assert!(parse(&["pyo", "deploy", "--ref", "v1", "-f", "compose.yml"]).is_err());
        // Planning and pruning are for a Compose file.
        assert!(parse(&["pyo", "deploy", "--dry-run"]).is_err());
        assert!(parse(&["pyo", "deploy", "--prune"]).is_err());
        let Ok(Command::Env {
            command: Some(EnvCommand::Pull {
                file, out, secrets, ..
            }),
            ..
        }) = parse(&["pyo", "env", "pull", "--file", "prod.env", "--secrets"])
        else {
            panic!("env pull didn't parse");
        };
        assert_eq!(
            (file.as_str(), out.as_deref(), secrets),
            (".env", Some("prod.env"), true)
        );
    }

    #[test]
    fn outbound_parses() {
        let parse = |args: &[&str]| Cli::try_parse_from(args);
        assert!(matches!(
            parse(&["pyo", "outbound", "-s", "api", "--server", "server-1", "--backup", "server-2"]),
            Ok(Cli { command: Command::Outbound { server: Some(s), backup: Some(b), off: false, .. }, .. }) if s == "server-1" && b == "server-2"
        ));
        assert!(parse(&["pyo", "outbound"]).is_ok());
        assert!(parse(&["pyo", "outbound", "--off"]).is_ok());
        assert!(parse(&["pyo", "outbound", "--off", "--server", "a"]).is_err());
        assert!(parse(&["pyo", "outbound", "--backup", "a"]).is_err());
    }

    #[test]
    fn scale_parses() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.command);
        let Ok(Command::Scale {
            replicas,
            which,
            yes,
        }) = parse(&["pyo", "scale", "3", "-s", "shop/api"])
        else {
            panic!("scale didn't parse");
        };
        assert_eq!(
            (replicas, which.service.as_deref(), yes),
            (Some(3), Some("shop/api"), false)
        );
        assert!(matches!(
            parse(&["pyo", "scale", "-s", "api", "40", "--yes"]),
            Ok(Command::Scale {
                replicas: Some(40),
                yes: true,
                ..
            })
        ));
        // No number: shows what runs now.
        assert!(matches!(
            parse(&["pyo", "scale"]),
            Ok(Command::Scale { replicas: None, .. })
        ));
        // At least 1, and no more than Kubernetes counts.
        assert!(parse(&["pyo", "scale", "0"]).is_err());
        assert!(parse(&["pyo", "scale", "-1"]).is_err());
        assert!(parse(&["pyo", "scale", "2147483648"]).is_err());
        assert!(parse(&["pyo", "scale", "two"]).is_err());
    }

    #[test]
    fn sandbox_commands_map_to_the_api() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.command);
        let Ok(Command::Sandbox {
            command: sandbox::Command::Exec { id, command, .. },
            team,
        }) = parse(&[
            "pyo", "sandbox", "exec", "sbx_a", "--team", "acme", "--", "ls", "-la",
        ])
        else {
            panic!("exec didn't parse");
        };
        assert_eq!((id.as_str(), team.as_deref()), ("sbx_a", Some("acme")));
        assert_eq!(command, ["ls", "-la"]);
        assert!(matches!(
            parse(&[
                "pyo", "sandbox", "create", "node-22", "--ttl", "1h", "-e", "A=1"
            ]),
            Ok(Command::Sandbox {
                command: sandbox::Command::Create { .. },
                ..
            })
        ));
        assert!(matches!(
            parse(&["pyo", "sandbox", "servers", "rm", "sandbox-1", "-y"]),
            Ok(Command::Sandbox {
                command: sandbox::Command::Servers { .. },
                ..
            })
        ));
        assert!(parse(&["pyo", "sandbox", "create", "x", "--network", "wifi"]).is_err());
        assert!(parse(&["pyo", "sandbox", "exec", "sbx_a"]).is_err());
    }

    #[test]
    fn agents_parses() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.command);
        let Ok(Command::Agents {
            clients,
            yes,
            dry_run,
        }) = parse(&["pyo", "agents", "--client", "claude,vscode", "--client", "codex", "-y"])
        else {
            panic!("agents didn't parse");
        };
        assert_eq!(
            clients,
            [agents::Client::Claude, agents::Client::Vscode, agents::Client::Codex]
        );
        assert!(yes && !dry_run);
        assert!(parse(&["pyo", "agents", "--client", "emacs"]).is_err());
        assert!(matches!(
            parse(&["pyo", "agents", "--dry-run"]),
            Ok(Command::Agents { dry_run: true, .. })
        ));
    }

    #[test]
    fn json_is_one_flag_for_the_read_commands() {
        let cli = |args: &[&str]| Cli::try_parse_from(args).unwrap();
        // Before or after the command, as before for status and sandbox.
        for args in [
            &["pyo", "--json", "status"][..],
            &["pyo", "status", "--json", "-s", "shop/api"],
            &["pyo", "logs", "-f", "--json"],
            &["pyo", "env", "--json"],
            &["pyo", "env", "list", "--json"],
            &["pyo", "domain", "list", "--json"],
            &["pyo", "firewall", "list", "--json"],
            &["pyo", "volume", "list", "--json"],
            &["pyo", "volume", "snapshots", "data", "--json"],
            &["pyo", "cloudflare", "zones", "--json"],
            &["pyo", "cloudflare", "tunnel", "status", "--json"],
            &["pyo", "whoami", "--json"],
            &["pyo", "sandbox", "ls", "--json"],
            &["pyo", "sandbox", "get", "sbx_a", "--json"],
            &["pyo", "sandbox", "servers", "ls", "--json"],
            &["pyo", "sandbox", "templates", "ls", "--json"],
            &["pyo", "sandbox", "ports", "ls", "sbx_a", "--json"],
        ] {
            let c = cli(args);
            assert!(c.json && takes_json(&c.command), "{args:?}");
        }
        // Commands that change things say --json isn't theirs.
        for args in [
            &["pyo", "deploy", "--json"][..],
            &["pyo", "env", "set", "A=1", "--json"],
            &["pyo", "domain", "add", "a.example.com", "--json"],
            &["pyo", "sandbox", "rm", "sbx_a", "--json"],
            &["pyo", "sandbox", "servers", "rm", "sandbox-1", "--json"],
        ] {
            let c = cli(args);
            assert!(c.json && !takes_json(&c.command), "{args:?}");
        }
        assert!(!cli(&["pyo", "status"]).json);
        // A command run in a sandbox keeps its own --json.
        let Command::Sandbox {
            command: sandbox::Command::Exec { command, .. },
            ..
        } = cli(&["pyo", "sandbox", "exec", "sbx_a", "jq", "--json"]).command
        else {
            panic!("exec didn't parse");
        };
        assert_eq!(command, ["jq", "--json"]);
    }
}
