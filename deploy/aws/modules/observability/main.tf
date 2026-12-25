# What AWS itself knows about trouble (decision 11 (part 3)): CloudWatch
# alarms and events of the database, its backups, Valkey and the files, to the
# topics of modules/alerts; and the secret and role of the metrics collector
# (kubernetes/observability). In AWS, not in Grafana, so that no account
# outside this one needs a role in it, and a stopped collector hides none.

locals {
  gib = 1024 * 1024 * 1024
  cache_nodes = {
    for n in range(var.cache_nodes) : format("%03d", n + 1) => "${var.cache_replication_group_id}-${format("%03d", n + 1)}"
  }

  # to: the topic. missing: what no data means.
  alarms = merge(
    {
      # RDS makes the disk larger by itself when under 10% is free, so this
      # little left means it no longer can: at its maximum, or refused.
      database-disk-full = {
        to         = "page"
        about      = "The database has under 5% of its disk free and did not grow: past zero it stops taking writes"
        namespace  = "AWS/RDS", metric = "FreeStorageSpace", statistic = "Minimum"
        dimensions = { DBInstanceIdentifier = var.db_identifier }
        comparison = "LessThanThreshold", threshold = var.db_storage_gb * local.gib * 0.05
        period     = 300, periods = 3, missing = "ignore", ok = false
      }
      database-disk = {
        to         = "morning"
        about      = "The database has under 20% of its first disk size free"
        namespace  = "AWS/RDS", metric = "FreeStorageSpace", statistic = "Minimum"
        dimensions = { DBInstanceIdentifier = var.db_identifier }
        comparison = "LessThanThreshold", threshold = var.db_storage_gb * local.gib * 0.2
        period     = 3600, periods = 3, missing = "ignore", ok = false
      }
      # Two missed days, not one late job. No data is no backup.
      backups-missing = {
        to         = "day"
        about      = "AWS Backup has made no recovery point of the database in 48 hours (point in time recovery is separate and may be fine)"
        namespace  = "AWS/Backup", metric = "NumberOfBackupJobsCompleted", statistic = "Sum"
        dimensions = { BackupVaultName = var.backup_vault_name }
        comparison = "LessThanThreshold", threshold = 1
        period     = 86400, periods = 2, missing = "breaching", ok = true
      }
      valkey-empty = {
        to         = "morning"
        about      = "Valkey holds nothing: it restarted empty, and everyone was signed out"
        namespace  = "AWS/ElastiCache", metric = "CurrItems", statistic = "Maximum"
        dimensions = { CacheClusterId = local.cache_nodes["001"] }
        comparison = "LessThanThreshold", threshold = 1
        period     = 300, periods = 1, missing = "ignore", ok = false
      }
    },
    { for k, id in local.cache_nodes : "valkey-memory-${k}" => {
      to         = "morning"
      about      = "Valkey uses over 80% of its memory"
      namespace  = "AWS/ElastiCache", metric = "DatabaseMemoryUsagePercentage", statistic = "Average"
      dimensions = { CacheClusterId = id }
      comparison = "GreaterThanThreshold", threshold = 80
      period     = 300, periods = 6, missing = "ignore", ok = false
    } },
    # The first node stops being the primary, or is it again: each is one
    # completed failover. A single node (asleep) has none.
    var.cache_nodes < 2 ? {} : {
      valkey-failover = {
        to         = "morning"
        about      = "Valkey failed over: ${local.cache_nodes["001"]} is no longer the primary (ALARM), or is again (OK)"
        namespace  = "AWS/ElastiCache", metric = "IsMaster", statistic = "Maximum"
        dimensions = { CacheClusterId = local.cache_nodes["001"] }
        comparison = "LessThanThreshold", threshold = 1
        period     = 60, periods = 2, missing = "ignore", ok = true
      }
    },
    { for site, b in var.file_buckets : "files-not-copied-${site}" => {
      to         = "morning"
      about      = "Files of ${site} were not copied to the other region"
      namespace  = "AWS/S3", metric = "OperationsFailedReplication", statistic = "Sum"
      dimensions = { SourceBucket = b.bucket, DestinationBucket = b.replica, RuleId = b.rule }
      comparison = "GreaterThanThreshold", threshold = 0
      period     = 3600, periods = 1, missing = "ignore", ok = false
    } },
  )

  events = {
    database-failover = {
      to    = "morning"
      about = "The database failed over, or reported a failure"
      pattern = {
        source      = ["aws.rds"]
        detail-type = ["RDS DB Instance Event"]
        detail      = { SourceIdentifier = [var.db_identifier], EventCategories = ["failover", "failure", "low storage"] }
      }
      paths    = { time = "$.time", what = "$.detail.Message", id = "$.detail.EventID", name = "$.detail.SourceIdentifier" }
      template = ["Database <name>: <what>", "event: <id>", "time (UTC): <time>"]
    }
    backup-failed = {
      to    = "morning"
      about = "A backup, or its copy to the other region, failed: the next day's tries again"
      pattern = {
        source      = ["aws.backup"]
        detail-type = ["Backup Job State Change", "Copy Job State Change"]
        detail      = { state = ["FAILED", "ABORTED", "EXPIRED"] }
      }
      paths    = { time = "$.time", what = "$.detail-type", state = "$.detail.state", why = "$.detail.statusMessage" }
      template = ["AWS Backup: <what>, <state>.", "why: <why>", "time (UTC): <time>"]
    }
    # By anyone, an operator too: nothing here ever turns it off.
    point-in-time-recovery-off = {
      to    = "day"
      about = "Point in time recovery of a database was turned off"
      pattern = {
        source      = ["aws.rds"]
        detail-type = ["AWS API Call via CloudTrail"]
        detail      = { eventName = ["ModifyDBInstance"], requestParameters = { backupRetentionPeriod = [0] } }
      }
      paths    = { time = "$.time", who = "$.detail.userIdentity.arn", name = "$.detail.requestParameters.dBInstanceIdentifier" }
      template = ["Point in time recovery of database <name> was turned off by <who>.", "time (UTC): <time>"]
    }
  }
}

resource "aws_cloudwatch_metric_alarm" "this" {
  for_each            = local.alarms
  alarm_name          = "${var.name}-${each.value.to}-${each.key}"
  alarm_description   = "${each.value.about} (docs/deployment/on-call.md)"
  namespace           = each.value.namespace
  metric_name         = each.value.metric
  statistic           = each.value.statistic
  dimensions          = each.value.dimensions
  comparison_operator = each.value.comparison
  threshold           = each.value.threshold
  period              = each.value.period
  evaluation_periods  = each.value.periods
  treat_missing_data  = each.value.missing
  alarm_actions       = [var.topic_arns[each.value.to]]
  ok_actions          = each.value.ok ? [var.topic_arns[each.value.to]] : []
}

resource "aws_cloudwatch_event_rule" "this" {
  for_each      = local.events
  name          = "${var.name}-${each.value.to}-${each.key}"
  description   = each.value.about
  event_pattern = jsonencode(each.value.pattern)
}

resource "aws_cloudwatch_event_target" "this" {
  for_each = local.events
  rule     = aws_cloudwatch_event_rule.this[each.key].name
  arn      = var.topic_arns[each.value.to]
  input_transformer {
    input_paths    = each.value.paths
    input_template = join("\n", [for l in concat(each.value.template, ["rule: ${each.value.about}"]) : "\"${l}\""])
  }
}

# ---- The collector's secret (setup-observability.sh fills it) ----

# Grafana's address and token, and each site's METRICS_TOKEN: copies, so that
# the collector's role reads no site's own secrets.
resource "aws_secretsmanager_secret" "collector" {
  name                    = "${var.name}/observability/collector"
  kms_key_id              = var.secrets_kms_key_arn
  recovery_window_in_days = var.scratch ? 0 : 7
}

resource "aws_iam_role" "secrets_reader" {
  name = "${var.name}-secrets-observability"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = var.external_secrets_role_arn }
      Action    = ["sts:AssumeRole", "sts:TagSession"]
    }]
  })
}

resource "aws_iam_role_policy" "secrets_reader" {
  name = "read-collector-secret"
  role = aws_iam_role.secrets_reader.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = ["secretsmanager:GetSecretValue", "secretsmanager:DescribeSecret"]
        Resource = aws_secretsmanager_secret.collector.arn
      },
      {
        Effect    = "Allow"
        Action    = "kms:Decrypt"
        Resource  = var.secrets_kms_key_arn
        Condition = { StringEquals = { "kms:ViaService" = "secretsmanager.${var.region}.amazonaws.com" } }
      },
    ]
  })
}
