# Database placement

On **New database**, choose a region, server tags or individual servers.
With no rule, the cluster picks a server. A tag matches any server with
that tag. Servers used only for builds or GPUs aren't eligible.

In **Database settings → Placement**, saving a rule leaves running
instances on their current servers. Changing a tag does too. Pyo checks
the rule again when adding instances or read replicas. If an existing
instance in that group is outside the new placement, move it first or
include its server in the rule.

Owners and admins can request a move when the cluster reports portable
disks. The cluster reattaches the existing disks. It doesn't copy local
files. The default k3s local-path disks stay on their original server.
For those disks, include the original server in the rule.

Pyo applies placement to the read replicas first, then to the main
database. The database operator controls restarts within each group.
It can also restart instances already on matching servers. A single
instance is unavailable while it restarts. With replicas, connections
can drop during a primary change. The proposed destinations are estimates.
Check the reported servers after the move.

The `createDatabase` and `updateDatabase` operations accept `location`
or `placement`, for example `{"servers":[],"tags":["blue"]}`. Send
`null` for both fields to clear the rule. Omitting a field on update
keeps its current value. `moveDatabase` takes the database `id` and
returns the number of planned moves. The database's `move` field reports
progress. A timeout means Pyo couldn't confirm completion. Check the
running instances before trying again.
