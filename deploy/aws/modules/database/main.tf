# RDS for PostgreSQL 16 (decision 3). One instance per region install; each
# site has its own database and roles on it (README, Adding a site).
#
# The profile changes two things here: the instance class and Multi-AZ. Both
# are applied immediately, because the switch is run on purpose, in daytime
# (README, Sleeping and waking the platform).

resource "aws_kms_key" "db" {
  description         = "${var.name}: RDS storage, Performance Insights and the master secret"
  enable_key_rotation = true
}

resource "aws_kms_alias" "db" {
  name          = "alias/${var.name}-db"
  target_key_id = aws_kms_key.db.key_id
}

resource "aws_db_subnet_group" "this" {
  name       = var.name
  subnet_ids = var.subnet_ids
}

resource "aws_security_group" "db" {
  name        = "${var.name}-db"
  description = "Postgres from the cluster nodes only"
  vpc_id      = var.vpc_id
}

resource "aws_vpc_security_group_ingress_rule" "db_from_cluster" {
  security_group_id            = aws_security_group.db.id
  description                  = "Postgres from EKS nodes"
  referenced_security_group_id = var.client_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 5432
  to_port                      = 5432
}

resource "aws_db_parameter_group" "this" {
  name   = "${var.name}-pg16"
  family = "postgres16"

  parameter {
    name  = "rds.force_ssl"
    value = "1"
    # What AWS keeps in state; the provider default (immediate) differs and
    # replaced the block on every plan. The value is unchanged: no reboot.
    apply_method = "pending-reboot"
  }
  parameter {
    name  = "log_min_duration_statement"
    value = "1000"
  }
  parameter {
    name  = "idle_in_transaction_session_timeout"
    value = "60000"
  }
  # Trovato sets its own per statement.
  parameter {
    name  = "statement_timeout"
    value = "0"
  }
  # The temporary files of one session, in kB (4 GB): a query that sorts or
  # joins more fails instead of filling the disk. Set here because only a
  # superuser may set it on a role, and RDS gives nobody one
  # (kubernetes/dba/create-site.sql). It bounds the building of an index too.
  parameter {
    name  = "temp_file_limit"
    value = "4194304"
  }
  parameter {
    name  = "log_connections"
    value = "1"
  }
  parameter {
    name  = "log_disconnections"
    value = "1"
  }
}

resource "aws_db_instance" "this" {
  identifier     = var.name
  engine         = "postgres"
  engine_version = "16"
  instance_class = var.instance_class
  multi_az       = var.multi_az

  allocated_storage     = var.allocated_storage_gb
  max_allocated_storage = var.max_allocated_storage_gb
  storage_type          = "gp3"
  storage_encrypted     = true
  kms_key_id            = aws_kms_key.db.arn

  # RDS keeps the master password in Secrets Manager and rotates it; tofu
  # never sees it, so it is never in state.
  username                      = "trovato_admin"
  manage_master_user_password   = true
  master_user_secret_kms_key_id = aws_kms_key.db.arn

  db_subnet_group_name   = aws_db_subnet_group.this.name
  vpc_security_group_ids = [aws_security_group.db.id]
  parameter_group_name   = aws_db_parameter_group.this.name
  publicly_accessible    = false
  ca_cert_identifier     = "rds-ca-rsa2048-g1"

  # Point in time recovery: 14 days (decision 10).
  backup_retention_period = 14
  backup_window           = "01:00-01:30"
  copy_tags_to_snapshot   = true
  # Italian daytime, so a patch failover that runs long pages by day
  # (Tuesday 10:00 to 11:00 Europe/Rome in winter, 11:00 to 12:00 in summer).
  maintenance_window         = "tue:09:00-tue:10:00"
  auto_minor_version_upgrade = true
  apply_immediately          = true

  iam_database_authentication_enabled = true
  enabled_cloudwatch_logs_exports     = ["postgresql"]
  performance_insights_enabled        = true
  performance_insights_kms_key_id     = aws_kms_key.db.arn

  # Off only in the scratch environment, whose destroy must run.
  #trivy:ignore:AVD-AWS-0177
  deletion_protection       = var.deletion_protection
  skip_final_snapshot       = !var.deletion_protection
  final_snapshot_identifier = var.deletion_protection ? "${var.name}-final" : null
  delete_automated_backups  = !var.deletion_protection
}
