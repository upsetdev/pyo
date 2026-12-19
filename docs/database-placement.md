# Database placement

On **New database**, choose a region, server tags or individual servers.
With no rule, the cluster picks a server. A tag matches any server with
that tag. Servers used only for builds or GPUs aren't eligible.

When you create a database with high availability or add replicas to a
single instance, Pyo checks how many servers are available. If there is
one for each instance, Pyo requires separate servers for the primary
and its failover replicas. This also spreads Valkey's three Sentinels.
An instance waits if its server has no room. With fewer servers at setup,
instances can share a server. Losing that server can stop the database.
Read replicas don't count toward failover.

In **Database settings → Placement**, saving a rule leaves running
instances on their current servers. Changing a tag does too. Pyo checks
the rule again when adding instances or read replicas. If an existing
instance in that group is outside the new placement, move it first or
include its server in the rule.

Owners and admins can request a move with portable disks. The cluster
reattaches the existing disks.

Valkey can also move between servers with k3s local-path disks when it
has at least three instances on separate servers and Pyo enforces that
separation. Wait for all replicas to sync. Choose enough available
servers for the whole group. Pyo deletes each moving replica's disk
and rebuilds it from the primary on a new disk. The primary hands over
before its own disk is replaced. If the move times out, Pyo allows both
the old and new servers so the remaining disks can still mount. It
doesn't undo completed moves.

For other databases on local disks, keep the original servers in the rule.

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
