# ElastiCache for Valkey (decision 4). Launch: a primary and a replica in
# another zone with automatic failover. Asleep: one node. Rebuildable, so no
# snapshots: sessions, rate limits, caches and locks are lost on an empty
# restart, which the design accepts.
#
# The AUTH token is never in tofu (it would be in state): the cluster is
# created with in-transit encryption required and no token, and
# deploy/aws/scripts/init-secrets.sh sets one (ROTATE, then SET), which is how
# rotation changes it later. Until then only the cluster's security group
# reaches it.

resource "aws_kms_key" "cache" {
  description         = "${var.name}: Valkey at rest"
  enable_key_rotation = true
}

resource "aws_elasticache_subnet_group" "this" {
  name       = var.name
  subnet_ids = var.subnet_ids
}

resource "aws_security_group" "cache" {
  name        = "${var.name}-cache"
  description = "Valkey from the cluster's nodes only"
  vpc_id      = var.vpc_id
}

resource "aws_vpc_security_group_ingress_rule" "cache_from_cluster" {
  security_group_id            = aws_security_group.cache.id
  description                  = "Valkey from EKS nodes"
  referenced_security_group_id = var.client_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 6379
  to_port                      = 6379
}

# Its own group, so a parameter can be changed later without a new cluster.
resource "aws_elasticache_parameter_group" "this" {
  name   = "${var.name}-valkey8"
  family = "valkey8"
}

resource "aws_elasticache_replication_group" "this" {
  replication_group_id = var.name
  description          = "${var.name}: sessions, caches, rate limits, locks"
  engine               = "valkey"
  engine_version       = "8.1"
  parameter_group_name = aws_elasticache_parameter_group.this.name
  node_type            = var.node_type
  port                 = 6379

  num_cache_clusters         = var.nodes
  automatic_failover_enabled = var.nodes > 1
  multi_az_enabled           = var.nodes > 1

  subnet_group_name  = aws_elasticache_subnet_group.this.name
  security_group_ids = [aws_security_group.cache.id]

  at_rest_encryption_enabled = true
  kms_key_id                 = aws_kms_key.cache.arn
  transit_encryption_enabled = true
  transit_encryption_mode    = "required"

  maintenance_window         = "tue:09:00-tue:10:00"
  auto_minor_version_upgrade = true
  apply_immediately          = true
  # Rebuildable (decision 4): nothing is restored into it.
  snapshot_retention_limit = 0

  lifecycle {
    ignore_changes = [auth_token, auth_token_update_strategy]
  }
}
