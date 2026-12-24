# The two sizes of the platform (ruling 2). `profile` is the one variable
# that moves between them; switching is deploy/aws/scripts/set-profile.sh,
# which applies it and resizes the sites' pods (README, Sleeping and waking
# the platform). Nothing here deletes data: the database, the cache's
# contents on a resize, the buckets, backups and logs stay as they are.
#
# `db_transition` is the middle step of either switch: the sleep instance
# class with Multi-AZ on, so that each switch costs one failover and never a
# reboot of a single instance (to sleep: change the class while Multi-AZ,
# then drop the standby; to wake: add the standby, then change the class).
#
# Awake, any two of the three zones carry the whole launch load (decision 19
# (part 3)): three servers, one a zone, and four at most, two a node, so that
# after losing a zone the other two nodes hold them all.

locals {
  profiles = {
    launch = {
      db_instance_class   = "db.t4g.medium"
      db_multi_az         = true
      cache_node_type     = "cache.t4g.small"
      cache_nodes         = 2
      web_min_replicas    = 3
      web_max_replicas    = 4
      guardduty_protected = true
    }
    sleep = {
      db_instance_class   = "db.t4g.small"
      db_multi_az         = false
      cache_node_type     = "cache.t4g.micro"
      cache_nodes         = 1
      web_min_replicas    = 1
      web_max_replicas    = 2
      guardduty_protected = false
    }
  }
  chosen = local.profiles[var.profile]
  size = merge(local.chosen, var.db_transition ? {
    db_instance_class = local.profiles.sleep.db_instance_class
    db_multi_az       = true
  } : {})
}
