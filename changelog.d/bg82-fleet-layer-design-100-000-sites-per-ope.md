A design for running 100,000 hosted sites across many installs is in
`docs/design/fleet.md`: a registry of which install holds each site, kept in
its own small database; a router at each region's front door that maps a
host name to its install from a published map, so a move changes no DNS and
serving never depends on the fleet layer being up; installs created and
retired by one command; placement, rebalancing and fleet upgrades in waves;
paging by install, cell and fleet; and a part plan of 23 parts. Nothing is
built or applied yet.
