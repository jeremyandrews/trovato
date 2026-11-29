# Daily database snapshots by AWS Backup, copied to a Frankfurt vault under
# Vault Lock in compliance mode (decision 10): once the lock's grace period
# has passed, nobody, the root user included, can delete a recovery point
# before its retention runs out, so a compromised production account cannot
# take the backups with it. Point in time recovery (14 days) is RDS's own.

data "aws_partition" "current" {}

resource "aws_kms_key" "vault" {
  description         = "${var.name}: backup vault"
  enable_key_rotation = true
  tags                = { TrovatoProtected = var.scratch ? "false" : "true" }
}

resource "aws_kms_key" "vault_copy" {
  provider            = aws.copy
  description         = "${var.name}: backup vault copy"
  enable_key_rotation = true
  tags                = { TrovatoProtected = var.scratch ? "false" : "true" }
}

resource "aws_backup_vault" "this" {
  name          = var.name
  kms_key_arn   = aws_kms_key.vault.arn
  force_destroy = var.scratch
}

resource "aws_backup_vault" "copy" {
  provider      = aws.copy
  name          = "${var.name}-copy"
  kms_key_arn   = aws_kms_key.vault_copy.arn
  force_destroy = var.scratch
}

# Compliance mode: after changeable_for_days the lock itself cannot be
# removed. Off in the scratch environment, whose destroy must succeed.
resource "aws_backup_vault_lock_configuration" "copy" {
  count               = var.scratch ? 0 : 1
  provider            = aws.copy
  backup_vault_name   = aws_backup_vault.copy.name
  min_retention_days  = var.retention_days
  max_retention_days  = 400
  changeable_for_days = 3
}

resource "aws_backup_plan" "this" {
  name = var.name
  rule {
    rule_name         = "daily"
    target_vault_name = aws_backup_vault.this.name
    # 03:00 UTC, after the nightly RDS backup window.
    schedule          = "cron(0 3 * * ? *)"
    start_window      = 60
    completion_window = 360
    lifecycle {
      delete_after = var.retention_days
    }
    copy_action {
      destination_vault_arn = aws_backup_vault.copy.arn
      lifecycle {
        delete_after = var.retention_days
      }
    }
  }
}

resource "aws_iam_role" "backup" {
  name = "${var.name}-backup"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "backup.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iam_role_policy_attachment" "backup" {
  role       = aws_iam_role.backup.name
  policy_arn = "arn:${data.aws_partition.current.partition}:iam::aws:policy/service-role/AWSBackupServiceRolePolicyForBackup"
}

resource "aws_backup_selection" "db" {
  name         = "database"
  plan_id      = aws_backup_plan.this.id
  iam_role_arn = aws_iam_role.backup.arn
  resources    = var.resource_arns
}
