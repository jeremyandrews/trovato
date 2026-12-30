A `trovato` command on a site on AWS runs in a pod of its own now, made from
the site's Deployment by `deploy/aws/scripts/work-pod.sh`, and no longer in a
server's container. Commands ran in the servers' own memory: each started a
second kernel inside a server, about 470 MB on top of the 660 MB a warm
server holds, against a limit of 1 GiB, and on 2026-12-30 that killed a server
during a site load. The work pod has the servers' image, settings, Secret,
volumes and security settings, no probe, memory of its own and a deadline, and
it is no server to the Service, the autoscaler, the disruption budget or the
zone spread. `load-network.sh` does its whole load in one work pod and removes
it at the end, and the README's install and password commands use
`work-pod.sh`.

The servers' memory limit is 1536Mi in the site template and the `network`
manifest, as it is live, and the request is 768Mi, what a warm server holds,
with two still fitting one `t4g.medium`. A site's `PLUGIN_OVERRIDES` comes
from the committed `deploy/aws/plugin-overrides.json`, which `render-site.sh`
reads, so a new render of `network` keeps `trovato_groups` instead of dropping
the line that was written into its manifest by hand.
