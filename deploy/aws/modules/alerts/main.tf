# Security alerts from the audit trail (decision 7 and decision 11, rule 5).
# Two topics: `page` (Pushover emergency priority, through its email gateway;
# repeats until acknowledged) and `morning` (plain email). EventBridge sees
# CloudTrail's events in the region they happen in: IAM, STS and console
# sign-in in us-east-1, so this module is applied there with `global = true`,
# and in the home region with `global = false` for GuardDuty and the rest.
#
# What pages: root use, any IAM change by anyone but the admins' Identity
# Center role and the bootstrap role (theirs are morning items: a tofu apply
# changes IAM and must not wake its own operator), any use at all of the SES
# SMTP user's key against an AWS API (it is for SMTP only), tampering with
# CloudTrail, a backup vault, a KMS key or a bucket's public access, and
# GuardDuty findings of high severity.

data "aws_partition" "current" {}
data "aws_region" "current" {}

locals {
  partition       = data.aws_partition.current.partition
  scopes          = concat(var.global ? ["global"] : ["regional"], var.guardduty ? ["guardduty"] : [])
  not_an_operator = [{ "anything-but" = { wildcard = var.operator_role_patterns } }]
  an_operator     = [for p in var.operator_role_patterns : { wildcard = p }]

  # scope: global (us-east-1 only), regional (every other instance), or
  # guardduty (where GuardDuty findings are routed).
  all_page_rules = {
    root-activity = {
      scope       = "global"
      description = "The root user signed in or called an API"
      pattern = jsonencode({
        detail-type = ["AWS Console Sign In via CloudTrail", "AWS API Call via CloudTrail"]
        detail      = { userIdentity = { type = ["Root"] } }
      })
    }
    iam-change-by-other = {
      scope       = "global"
      description = "IAM changed by a principal that is not an operator"
      pattern = jsonencode({
        source      = ["aws.iam"]
        detail-type = ["AWS API Call via CloudTrail"]
        detail      = { eventName = local.iam_change_events, userIdentity = { arn = local.not_an_operator } }
      })
    }
    smtp-key-used-on-an-api-global = {
      scope       = "global"
      description = "The SES SMTP user's key was used against an AWS API"
      pattern = jsonencode({
        detail-type = ["AWS API Call via CloudTrail", "AWS Console Sign In via CloudTrail"]
        detail      = { userIdentity = { userName = [var.smtp_user_name] } }
      })
    }
    smtp-key-used-on-an-api = {
      scope       = "regional"
      description = "The SES SMTP user's key was used against an AWS API"
      pattern = jsonencode({
        detail-type = ["AWS API Call via CloudTrail"]
        detail      = { userIdentity = { userName = [var.smtp_user_name] } }
      })
    }
    audit-or-backup-tampering = {
      scope       = "regional"
      description = "CloudTrail, a backup vault, a KMS key or public access changed by a principal that is not an operator"
      pattern = jsonencode({
        detail-type = ["AWS API Call via CloudTrail"]
        detail = {
          eventSource  = ["cloudtrail.amazonaws.com", "backup.amazonaws.com", "kms.amazonaws.com", "s3.amazonaws.com"]
          eventName    = local.tamper_events
          userIdentity = { arn = local.not_an_operator }
        }
      })
    }
    guardduty-high = {
      scope       = "guardduty"
      description = "GuardDuty finding of high or critical severity"
      pattern = jsonencode({
        source      = ["aws.guardduty"]
        detail-type = ["GuardDuty Finding"]
        detail      = { severity = [{ numeric = [">=", 7] }] }
      })
    }
  }

  all_morning_rules = {
    iam-change-by-operator = {
      scope       = "global"
      description = "IAM changed by an operator (expected during an apply)"
      pattern = jsonencode({
        source      = ["aws.iam"]
        detail-type = ["AWS API Call via CloudTrail"]
        detail      = { eventName = local.iam_change_events, userIdentity = { arn = local.an_operator } }
      })
    }
    guardduty-medium = {
      scope       = "guardduty"
      description = "GuardDuty finding of medium severity"
      pattern = jsonencode({
        source      = ["aws.guardduty"]
        detail-type = ["GuardDuty Finding"]
        detail      = { severity = [{ numeric = [">=", 4, "<", 7] }] }
      })
    }
  }

  page_rules    = { for k, r in local.all_page_rules : k => r if contains(local.scopes, r.scope) }
  morning_rules = { for k, r in local.all_morning_rules : k => r if contains(local.scopes, r.scope) }

  iam_change_events = [
    "CreateUser", "CreateAccessKey", "CreateLoginProfile", "UpdateLoginProfile",
    "AttachUserPolicy", "AttachRolePolicy", "AttachGroupPolicy",
    "PutUserPolicy", "PutRolePolicy", "PutGroupPolicy",
    "CreatePolicyVersion", "SetDefaultPolicyVersion", "UpdateAssumeRolePolicy",
    "AddUserToGroup", "CreateOpenIDConnectProvider", "CreateSAMLProvider",
    "DeactivateMFADevice", "DeleteVirtualMFADevice",
  ]
  tamper_events = [
    "StopLogging", "DeleteTrail", "UpdateTrail", "PutEventSelectors",
    "DeleteBackupVault", "DeleteBackupVaultLockConfiguration", "DeleteRecoveryPoint",
    "PutBackupVaultAccessPolicy", "DeleteBackupPlan", "UpdateBackupPlan",
    "ScheduleKeyDeletion", "DisableKey", "PutKeyPolicy",
    "DeleteBucketPolicy", "PutBucketPolicy", "DeleteBucketPublicAccessBlock", "PutBucketPublicAccessBlock",
    "PutBucketAcl", "PutObjectAcl",
  ]
}

resource "aws_kms_key" "topics" {
  description         = "${var.name}: alert topics (${data.aws_region.current.region})"
  enable_key_rotation = true
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "Account"
        Effect    = "Allow"
        Principal = { AWS = "arn:${local.partition}:iam::${var.account_id}:root" }
        Action    = "kms:*"
        Resource  = "*"
      },
      {
        Sid       = "EventBridge"
        Effect    = "Allow"
        Principal = { Service = "events.amazonaws.com" }
        Action    = ["kms:GenerateDataKey*", "kms:Decrypt"]
        Resource  = "*"
      },
    ]
  })
}

resource "aws_sns_topic" "alerts" {
  for_each          = toset(["page", "morning"])
  name              = "${var.name}-${each.value}"
  kms_master_key_id = aws_kms_key.topics.arn
}

resource "aws_sns_topic_policy" "alerts" {
  for_each = aws_sns_topic.alerts
  arn      = each.value.arn
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "events.amazonaws.com" }
      Action    = "sns:Publish"
      Resource  = each.value.arn
      Condition = { StringEquals = { "aws:SourceAccount" = var.account_id } }
    }]
  })
}

resource "aws_sns_topic_subscription" "page" {
  for_each  = toset(var.page_emails)
  topic_arn = aws_sns_topic.alerts["page"].arn
  protocol  = "email"
  endpoint  = each.value
}

resource "aws_sns_topic_subscription" "morning" {
  for_each  = toset(var.morning_emails)
  topic_arn = aws_sns_topic.alerts["morning"].arn
  protocol  = "email"
  endpoint  = each.value
}

resource "aws_cloudwatch_event_rule" "page" {
  for_each      = local.page_rules
  name          = "${var.name}-page-${each.key}"
  description   = each.value.description
  event_pattern = each.value.pattern
}

resource "aws_cloudwatch_event_target" "page" {
  for_each = local.page_rules
  rule     = aws_cloudwatch_event_rule.page[each.key].name
  arn      = aws_sns_topic.alerts["page"].arn
}

resource "aws_cloudwatch_event_rule" "morning" {
  for_each      = local.morning_rules
  name          = "${var.name}-morning-${each.key}"
  description   = each.value.description
  event_pattern = each.value.pattern
}

resource "aws_cloudwatch_event_target" "morning" {
  for_each = local.morning_rules
  rule     = aws_cloudwatch_event_rule.morning[each.key].name
  arn      = aws_sns_topic.alerts["morning"].arn
}
