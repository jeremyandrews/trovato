The AWS network names the plugin that its image adds under a name of the
kernel's: `PLUGIN_OVERRIDES` is `trovato_groups` in
`deploy/aws/sites/network/30-config.yaml`. Since plugin names are checked, a
`trovato_` plugin outside the kernel's own directory loads only when that
setting names it, and the travel site keeps its groups in such a plugin. The
kernel the network runs until its next move ignores the setting. The line is
written by hand, so whoever renders the manifests again keeps it.
