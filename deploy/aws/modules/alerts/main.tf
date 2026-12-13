# Security alerts from the audit trail (decision 7 and decision 11, rule 5).
# Two topics: `page` (Pushover emergency priority, through its email gateway;
# repeats until acknowledged) and `morning` (plain email). EventBridge sees
# CloudTrail's events in the region they happen in: IAM, STS, Organizations
# and console sign-in in us-east-1, so this module is applied there with
# `global = true`, and with `global = false` in every other region where
# something of ours lives (the home region, the copy region, the trail's).
#
# AWS service linked roles are neither pages nor morning items, apart from
# AWSServiceRoleForSSO, which callers list as an operator so that its IAM
# provisioning is a morning item. EKS Auto
# Mode, for one, keeps its own EventBridge rule up to date as
# AWSServiceRoleForAmazonEKS, and that is a PutRule on a watched service.
# `aws_service_role_patterns` (default: every AWSServiceRoleFor* session in
# this account) is left out of every `-by-other` page rule, and the
# `-by-operator` morning rules stay on operators only, so service role churn
# sends nothing. This is safe because only the AWS service can assume its
# linked role, its permissions are AWS managed, and a person who steers a
# service does so through their own API call, which CloudTrail records under
# their own identity and these rules still see. Root use, the SMTP key, the
# management account's access role, stopping a trail and GuardDuty findings do
# not filter on who made the call and page for service roles too.
#
# What pages: root use; any use at all of the SES SMTP user's key against an
# AWS API (it is for SMTP only), read-only calls included; any change by
# anyone but an operator (the admins' Identity Center role, the bootstrap
# role, Identity Center's own provisioning) or a service linked role, to IAM, cluster access, Identity
# Center, the organization's policies, CloudTrail, a backup vault, a KMS key
# or a bucket's policy or public access, or to the alerts themselves (a rule,
# a topic, GuardDuty, the flow logs); stopping or deleting a trail, or
# changing the management account's access role, by anyone; GuardDuty
# findings of high severity. An operator's changes of the
# same kinds are morning items: a tofu apply makes them and must not wake its
# own operator.
#
# Not seen: a call made in a region where no instance runs. The SMTP key can
# send only from the NAT gateway's address and is denied everything else, so
# such a call is a refused probe; its use from inside the network is seen.

data "aws_partition" "current" {}
data "aws_region" "current" {}

locals {
  partition             = data.aws_partition.current.partition
  scopes                = concat(["any"], var.global ? ["global"] : ["regional"], var.guardduty ? ["guardduty"] : [])
  service_role_patterns = coalesce(var.aws_service_role_patterns, ["arn:${local.partition}:sts::${var.account_id}:assumed-role/AWSServiceRoleFor*/*"])
  # A page rule for a change is for anyone who is neither an operator nor an
  # AWS service linked role.
  paged_principals = [{ "anything-but" = { wildcard = concat(var.operator_role_patterns, local.service_role_patterns) } }]
  an_operator      = [for p in var.operator_role_patterns : { wildcard = p }]

  # Changes watched by service, each paged when made by anyone but an
  # operator and a morning item when an operator makes it. scope: global
  # (us-east-1 only), regional (every other instance) or any.
  watched = {
    iam = {
      scope       = "global"
      description = "IAM changed"
      sources     = ["iam.amazonaws.com"]
      events      = local.iam_change_events
    }
    organization = {
      scope       = "global"
      description = "The organization or its policies changed"
      sources     = ["organizations.amazonaws.com"]
      events = [
        "DetachPolicy", "UpdatePolicy", "DeletePolicy", "AttachPolicy", "CreatePolicy",
        "DisablePolicyType", "MoveAccount", "RemoveAccountFromOrganization", "LeaveOrganization",
        "DisableAWSServiceAccess", "DeregisterDelegatedAdministrator", "RegisterDelegatedAdministrator",
      ]
    }
    identity-center = {
      scope       = "regional"
      description = "Identity Center users, permission sets or assignments changed"
      sources     = ["sso.amazonaws.com", "identitystore.amazonaws.com"]
      events = [
        "CreateAccountAssignment", "CreatePermissionSet", "UpdatePermissionSet",
        "AttachManagedPolicyToPermissionSet", "PutInlinePolicyToPermissionSet",
        "AttachCustomerManagedPolicyReferenceToPermissionSet", "PutPermissionsBoundaryToPermissionSet",
        "CreateUser", "UpdateUser", "CreateGroup", "CreateGroupMembership",
        "CreateTrustedTokenIssuer", "CreateApplication", "PutApplicationAssignmentConfiguration",
      ]
    }
    cluster-access = {
      scope       = "regional"
      description = "Who may reach the cluster or a secret changed"
      sources     = ["eks.amazonaws.com", "secretsmanager.amazonaws.com"]
      events = [
        "CreateAccessEntry", "UpdateAccessEntry", "AssociateAccessPolicy",
        "CreatePodIdentityAssociation", "UpdatePodIdentityAssociation", "UpdateClusterConfig",
        "PutResourcePolicy",
      ]
    }
    audit-or-backup = {
      scope       = "regional"
      description = "CloudTrail, a backup vault, a KMS key, a bucket's policy, a log group or the database's settings changed"
      sources     = ["cloudtrail.amazonaws.com", "backup.amazonaws.com", "kms.amazonaws.com", "s3.amazonaws.com", "logs.amazonaws.com", "rds.amazonaws.com"]
      events      = local.tamper_events
    }
    alerting = {
      scope       = "any"
      description = "An alert rule, an alert topic or its key, GuardDuty or the flow logs changed"
      sources     = ["events.amazonaws.com", "sns.amazonaws.com", "guardduty.amazonaws.com", "ec2.amazonaws.com", "kms.amazonaws.com"]
      events = [
        "DisableRule", "DeleteRule", "PutRule", "PutTargets", "RemoveTargets",
        "DeleteTopic", "SetTopicAttributes", "SetSubscriptionAttributes", "AddPermission", "RemovePermission", "Unsubscribe", "PutDataProtectionPolicy",
        "DisableKey", "ScheduleKeyDeletion", "PutKeyPolicy", "TagResource", "UntagResource",
        "UpdateDetector", "DeleteDetector", "CreateFilter", "UpdateFilter", "DeleteMembers",
        "CreateIPSet", "UpdateIPSet", "CreateTrustedEntitySet", "UpdateTrustedEntitySet",
        "DisassociateFromAdministratorAccount", "DeleteFlowLogs",
      ]
    }
  }

  # all_events: read-only calls too. A rule in the default state sees only
  # calls that change something.
  all_page_rules = merge(
    {
      root-activity = {
        scope       = "any"
        all_events  = true
        description = "The root user signed in or called an API"
        pattern = jsonencode({
          detail-type = ["AWS Console Sign In via CloudTrail", "AWS API Call via CloudTrail"]
          detail      = { userIdentity = { type = ["Root"] } }
        })
      }
      smtp-key-used-on-an-api = {
        scope       = "any"
        all_events  = true
        description = "The SES SMTP user's key was used against an AWS API"
        pattern = jsonencode({
          detail-type = ["AWS API Call via CloudTrail", "AWS Console Sign In via CloudTrail"]
          detail      = { userIdentity = { userName = [var.smtp_user_name] } }
        })
      }
      access-role-changed = {
        scope       = "global"
        all_events  = false
        description = "The role the management account reaches this account through changed (by anyone)"
        pattern = jsonencode({
          source      = ["aws.iam"]
          detail-type = ["AWS API Call via CloudTrail"]
          detail = {
            eventName         = local.access_role_events
            requestParameters = { roleName = ["OrganizationAccountAccessRole"] }
          }
        })
      }
      trail-stopped = {
        scope       = "regional"
        all_events  = false
        description = "A trail was stopped or deleted (by anyone)"
        pattern = jsonencode({
          source      = ["aws.cloudtrail"]
          detail-type = ["AWS API Call via CloudTrail"]
          detail      = { eventName = ["StopLogging", "DeleteTrail"] }
        })
      }
      guardduty-high = {
        scope       = "guardduty"
        all_events  = false
        description = "GuardDuty finding of high or critical severity"
        pattern = jsonencode({
          source      = ["aws.guardduty"]
          detail-type = ["GuardDuty Finding"]
          detail      = { severity = [{ numeric = [">=", 7] }] }
        })
      }
    },
    {
      for k, w in local.watched : "${k}-by-other" => {
        scope       = w.scope
        all_events  = false
        description = "${w.description} by a principal that is neither an operator nor an AWS service linked role"
        pattern = jsonencode({
          detail-type = ["AWS API Call via CloudTrail"]
          detail      = { eventSource = w.sources, eventName = w.events, userIdentity = { arn = local.paged_principals } }
        })
      }
    },
  )

  all_morning_rules = merge(
    {
      guardduty-medium = {
        scope       = "guardduty"
        all_events  = false
        description = "GuardDuty finding of medium severity"
        pattern = jsonencode({
          source      = ["aws.guardduty"]
          detail-type = ["GuardDuty Finding"]
          detail      = { severity = [{ numeric = [">=", 4, "<", 7] }] }
        })
      }
    },
    {
      for k, w in local.watched : "${k}-by-operator" => {
        scope       = w.scope
        all_events  = false
        description = "${w.description} by an operator (expected during an apply)"
        pattern = jsonencode({
          detail-type = ["AWS API Call via CloudTrail"]
          detail      = { eventSource = w.sources, eventName = w.events, userIdentity = { arn = local.an_operator } }
        })
      }
    },
  )

  page_rules    = { for k, r in local.all_page_rules : k => r if contains(local.scopes, r.scope) }
  morning_rules = { for k, r in local.all_morning_rules : k => r if contains(local.scopes, r.scope) }

  iam_change_events = [
    "CreateUser", "CreateAccessKey", "UpdateAccessKey", "CreateLoginProfile", "UpdateLoginProfile",
    "CreateServiceSpecificCredential", "UploadSSHPublicKey", "UploadSigningCertificate",
    "CreateRole", "AttachUserPolicy", "AttachRolePolicy", "AttachGroupPolicy",
    "PutUserPolicy", "PutRolePolicy", "PutGroupPolicy",
    "PutRolePermissionsBoundary", "DeleteRolePermissionsBoundary",
    "PutUserPermissionsBoundary", "DeleteUserPermissionsBoundary",
    "CreatePolicyVersion", "SetDefaultPolicyVersion", "UpdateAssumeRolePolicy",
    "AddUserToGroup", "CreateOpenIDConnectProvider", "AddClientIDToOpenIDConnectProvider",
    "UpdateOpenIDConnectProviderThumbprint", "CreateSAMLProvider", "UpdateSAMLProvider",
    "DeactivateMFADevice", "DeleteVirtualMFADevice",
    "DetachRolePolicy", "DeleteRolePolicy", "DeleteRole",
  ]
  access_role_events = [
    "UpdateAssumeRolePolicy", "DeleteRole", "AttachRolePolicy", "DetachRolePolicy", "PutRolePolicy",
    "DeleteRolePolicy", "PutRolePermissionsBoundary", "DeleteRolePermissionsBoundary", "UpdateRole",
    "TagRole", "UntagRole",
  ]
  tamper_events = [
    "StopLogging", "DeleteTrail", "UpdateTrail", "PutEventSelectors", "PutInsightSelectors",
    "DeleteBackupVault", "DeleteBackupVaultLockConfiguration", "PutBackupVaultLockConfiguration", "DeleteRecoveryPoint",
    "PutBackupVaultAccessPolicy", "DeleteBackupVaultAccessPolicy", "DeleteBackupPlan", "UpdateBackupPlan", "DeleteBackupSelection",
    "ScheduleKeyDeletion", "DisableKey", "PutKeyPolicy", "TagResource", "UntagResource",
    "DeleteBucketPolicy", "PutBucketPolicy", "DeleteBucketPublicAccessBlock", "PutBucketPublicAccessBlock",
    "PutBucketAcl", "PutObjectAcl", "PutBucketLifecycle", "PutBucketReplication", "DeleteBucketReplication",
    "PutBucketVersioning", "PutObjectLockConfiguration", "PutAccountPublicAccessBlock", "DeleteAccountPublicAccessBlock",
    "DeleteLogGroup", "PutRetentionPolicy", "DeleteDBInstance", "ModifyDBInstance",
  ]
}

resource "aws_kms_key" "topics" {
  description         = "${var.name}: alert topics (${data.aws_region.current.region})"
  enable_key_rotation = true
  # A disabled or re-policied key silences both topics, and it cannot page
  # about itself: only an operator may change it (envs/management,
  # KeepTheAlarmKeys), and the change is a page from every region
  # (watched: alerting).
  tags = { TrovatoAlerts = "true" }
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
        # No aws:SourceAccount or aws:SourceArn condition here: AWS does not
        # support them for EventBridge publishing to an encrypted topic, and
        # with one no alert would be delivered
        # (https://docs.aws.amazon.com/sns/latest/dg/sns-key-management.html).
        # The topic policy below keeps sns:Publish to this account's rules.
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
  state         = each.value.all_events ? "ENABLED_WITH_ALL_CLOUDTRAIL_MANAGEMENT_EVENTS" : "ENABLED"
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
  state         = each.value.all_events ? "ENABLED_WITH_ALL_CLOUDTRAIL_MANAGEMENT_EVENTS" : "ENABLED"
}

resource "aws_cloudwatch_event_target" "morning" {
  for_each = local.morning_rules
  rule     = aws_cloudwatch_event_rule.morning[each.key].name
  arn      = aws_sns_topic.alerts["morning"].arn
}
