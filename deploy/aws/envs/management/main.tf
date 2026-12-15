# The management account: Jeremy's own AWS account (ruling 4), which turns on
# AWS Organizations and holds nothing but the organization, its policies,
# Identity Center, billing and the organization trail (made by
# envs/log-archive with this account's provider). Every workload is in a
# member account.
#
# Moving billing to a company later changes the contact, payment and tax
# details of this account in the Billing console, never a resource here
# (README, Moving billing to a company).

provider "aws" {
  region = var.home_region
  default_tags {
    tags = { Project = "trovato", Environment = "management", ManagedBy = "opentofu" }
  }
}

# IAM, Organizations, STS and console sign-in events reach EventBridge in
# us-east-1 only.
provider "aws" {
  alias  = "global"
  region = "us-east-1"
  default_tags {
    tags = { Project = "trovato", Environment = "management", ManagedBy = "opentofu" }
  }
}

# Where the organization trail is (envs/log-archive): its own changes are
# seen only here.
provider "aws" {
  alias  = "trail"
  region = var.trail_region
  default_tags {
    tags = { Project = "trovato", Environment = "management", ManagedBy = "opentofu" }
  }
}

data "aws_caller_identity" "current" {}
data "aws_partition" "current" {}

locals {
  partition = data.aws_partition.current.partition
}

resource "aws_organizations_organization" "this" {
  feature_set = "ALL"
  aws_service_access_principals = [
    "cloudtrail.amazonaws.com",
    "iam.amazonaws.com",
    "sso.amazonaws.com",
    "account.amazonaws.com",
  ]
  enabled_policy_types = ["SERVICE_CONTROL_POLICY"]
}

resource "aws_organizations_organizational_unit" "security" {
  name      = "Security"
  parent_id = aws_organizations_organization.this.roots[0].id
}

resource "aws_organizations_organizational_unit" "workloads" {
  name      = "Workloads"
  parent_id = aws_organizations_organization.this.roots[0].id
}

# Scratch: torn down whole by tofu destroy, so only the rule that keeps it in
# the organization applies (the guardrails would refuse deleting its
# GuardDuty detector and its keys).
resource "aws_organizations_organizational_unit" "sandbox" {
  name      = "Sandbox"
  parent_id = aws_organizations_organization.this.roots[0].id
}

# Account emails: plus addresses on one mailbox work (README, step 3).
resource "aws_organizations_account" "log_archive" {
  name              = "trovato-log-archive"
  email             = var.account_emails.log_archive
  parent_id         = aws_organizations_organizational_unit.security.id
  close_on_deletion = false
  # Created after centralized root access, so it never has root credentials.
  depends_on = [aws_iam_organizations_features.root]
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_organizations_account" "prod_eu" {
  name              = "trovato-prod-eu"
  email             = var.account_emails.prod_eu
  parent_id         = aws_organizations_organizational_unit.workloads.id
  close_on_deletion = false
  # Created after centralized root access, so it never has root credentials.
  depends_on = [aws_iam_organizations_features.root]
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_organizations_account" "scratch" {
  count             = var.account_emails.scratch == "" ? 0 : 1
  name              = "trovato-scratch"
  email             = var.account_emails.scratch
  parent_id         = aws_organizations_organizational_unit.sandbox.id
  close_on_deletion = true
  # Created after centralized root access, so it never has root credentials.
  depends_on = [aws_iam_organizations_features.root]
}

# Milan is an opt-in region: on in every member account that uses it (the
# management account turns it on in the console, README step 1).
locals {
  milan_accounts = merge(
    { log_archive = aws_organizations_account.log_archive.id, prod_eu = aws_organizations_account.prod_eu.id },
    var.account_emails.scratch == "" ? {} : { scratch = aws_organizations_account.scratch[0].id },
  )
}

resource "aws_account_region" "milan" {
  for_each    = local.milan_accounts
  account_id  = each.value
  region_name = "eu-south-1"
  enabled     = true
}

# Member accounts have no root password or access key at all: root tasks
# are done from here, for one task at a time (centralized root access,
# https://docs.aws.amazon.com/IAM/latest/UserGuide/id_root-user.html#id_root-user-access-management).
resource "aws_iam_organizations_features" "root" {
  enabled_features = ["RootCredentialsManagement", "RootSessions"]
  depends_on       = [aws_organizations_organization.this]
}

# ---- Guardrails for every member account ----

# The operators, as the guardrails name them: the management account's
# access role (a tofu apply) and the admins' Identity Center role.
locals {
  operator_role_arns = [
    "arn:${local.partition}:iam::*:role/OrganizationAccountAccessRole",
    "arn:${local.partition}:iam::*:role/aws-reserved/sso.amazonaws.com/*AWSReservedSSO_${aws_ssoadmin_permission_set.admin.name}_*",
  ]
}

data "aws_iam_policy_document" "guardrails" {
  statement {
    sid       = "StayInTheOrganization"
    effect    = "Deny"
    actions   = ["organizations:LeaveOrganization"]
    resources = ["*"]
  }
  # No statement denies the root user: member accounts have no root
  # credentials at all (centralized root access, below), and a root session
  # taken from here is the way to undo a bucket policy that locks everyone
  # out. Root's sign-in, changes and reads outside a console session
  # page (modules/alerts).
  statement {
    sid    = "KeepTheAuditTrail"
    effect = "Deny"
    actions = [
      "cloudtrail:StopLogging",
      "cloudtrail:DeleteTrail",
      "cloudtrail:UpdateTrail",
      "cloudtrail:PutEventSelectors",
      "guardduty:DeleteDetector",
      "guardduty:DisassociateFromMasterAccount",
      "guardduty:DisassociateFromAdministratorAccount",
    ]
    resources = ["*"]
  }
  statement {
    sid       = "NoUnlockingBackups"
    effect    = "Deny"
    actions   = ["backup:DeleteBackupVaultLockConfiguration"]
    resources = ["*"]
  }
  # Object Lock and Vault Lock keep the logs and the backup copies, but not
  # the KMS keys they are encrypted with: a deleted key makes them unreadable
  # for good. The keys tagged TrovatoProtected (the logs key, the backup
  # vaults' keys, the file replicas' key) cannot be deleted, disabled,
  # re-tagged or given a new policy from inside a member account, by
  # anyone, its admins included. Only a session that came from the management
  # account (OrganizationAccountAccessRole) can, which a breach of production
  # does not give (README, Changing a protected key). Grants are not denied:
  # AWS Backup's copy jobs make them.
  statement {
    sid    = "KeepTheKeysOfTheCopies"
    effect = "Deny"
    actions = [
      "kms:ScheduleKeyDeletion",
      "kms:DisableKey",
      "kms:PutKeyPolicy",
      "kms:TagResource",
      "kms:UntagResource",
    ]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/TrovatoProtected"
      values   = ["true"]
    }
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = ["arn:${local.partition}:iam::*:role/OrganizationAccountAccessRole"]
    }
  }
  # The one exemption above is the role the management account reaches the
  # member accounts through, so that role itself is kept as it is: nobody in
  # a member account may change whom it trusts, its policies or its tags, or
  # delete it. Otherwise an admin of production could make it trust
  # production and then use the exemption. Any change to it pages
  # (modules/alerts, access-role-changed).
  statement {
    sid    = "KeepTheAccessRole"
    effect = "Deny"
    actions = [
      "iam:UpdateAssumeRolePolicy",
      "iam:DeleteRole",
      "iam:AttachRolePolicy",
      "iam:DetachRolePolicy",
      "iam:PutRolePolicy",
      "iam:DeleteRolePolicy",
      "iam:PutRolePermissionsBoundary",
      "iam:DeleteRolePermissionsBoundary",
      "iam:UpdateRole",
      "iam:TagRole",
      "iam:UntagRole",
    ]
    resources = ["arn:${local.partition}:iam::*:role/OrganizationAccountAccessRole"]
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = ["arn:${local.partition}:iam::*:role/OrganizationAccountAccessRole"]
    }
  }
  # The alert rules and topics (modules/alerts, all named trovato-*) are
  # changed only by an operator: the admins' Identity Center role or the
  # management account's access role (a tofu apply). A stolen workload role
  # cannot switch off what would report it.
  statement {
    sid    = "KeepTheAlarms"
    effect = "Deny"
    actions = [
      "events:DisableRule",
      "events:DeleteRule",
      "events:PutRule",
      "events:PutTargets",
      "events:RemoveTargets",
      "sns:DeleteTopic",
      "sns:SetTopicAttributes",
      "sns:SetSubscriptionAttributes",
      "sns:AddPermission",
      "sns:RemovePermission",
      "sns:Unsubscribe",
      "sns:PutDataProtectionPolicy",
    ]
    resources = [
      "arn:${local.partition}:events:*:*:rule/trovato-*",
      "arn:${local.partition}:sns:*:*:trovato-*",
    ]
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = local.operator_role_arns
    }
  }
  # The alert topics' keys (tagged TrovatoAlerts): a disabled key, or a
  # policy without EventBridge, silences both topics and cannot page about
  # itself. GuardDuty's detector and filters and the VPC flow logs likewise:
  # switching one off, or a filter that archives findings, hides what they
  # would report. Only an operator may change them.
  statement {
    sid    = "KeepTheAlarmKeys"
    effect = "Deny"
    actions = [
      "kms:ScheduleKeyDeletion",
      "kms:DisableKey",
      "kms:PutKeyPolicy",
      "kms:TagResource",
      "kms:UntagResource",
    ]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/TrovatoAlerts"
      values   = ["true"]
    }
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = local.operator_role_arns
    }
  }
  statement {
    sid    = "KeepTheWatchers"
    effect = "Deny"
    actions = [
      "guardduty:UpdateDetector",
      "guardduty:CreateFilter",
      "guardduty:UpdateFilter",
      # A trusted list suppresses every finding about what it names
      # (https://docs.aws.amazon.com/guardduty/latest/ug/guardduty_upload-lists.html).
      "guardduty:CreateIPSet",
      "guardduty:UpdateIPSet",
      "guardduty:CreateTrustedEntitySet",
      "guardduty:UpdateTrustedEntitySet",
      "ec2:DeleteFlowLogs",
    ]
    resources = ["*"]
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = local.operator_role_arns
    }
  }
  # The alerts tell an operator by the session's ARN, which carries the role's
  # name but not its path: a role made at another path and named like the
  # admins' Identity Center role would pass for it. Identity Center makes the
  # real ones through its service-linked role, which no SCP binds.
  statement {
    sid       = "NoLookalikeAdminRoles"
    effect    = "Deny"
    actions   = ["iam:CreateRole"]
    resources = ["arn:${local.partition}:iam::*:role/*AWSReservedSSO_*"]
  }
}

# Scratch's only rule (the Sandbox OU).
data "aws_iam_policy_document" "sandbox" {
  statement {
    sid       = "StayInTheOrganization"
    effect    = "Deny"
    actions   = ["organizations:LeaveOrganization"]
    resources = ["*"]
  }
}

resource "aws_organizations_policy" "sandbox" {
  name    = "trovato-sandbox"
  content = data.aws_iam_policy_document.sandbox.json
}

resource "aws_organizations_policy_attachment" "sandbox" {
  policy_id = aws_organizations_policy.sandbox.id
  target_id = aws_organizations_organizational_unit.sandbox.id
}

resource "aws_organizations_policy" "guardrails" {
  name    = "trovato-guardrails"
  content = data.aws_iam_policy_document.guardrails.json
}

resource "aws_organizations_policy_attachment" "guardrails" {
  for_each = {
    security  = aws_organizations_organizational_unit.security.id
    workloads = aws_organizations_organizational_unit.workloads.id
  }
  policy_id = aws_organizations_policy.guardrails.id
  target_id = each.value
}

# ---- People: IAM Identity Center ----
# The organization's Identity Center instance is turned on once in the
# console (README, step 4); everything in it is managed here.

data "aws_ssoadmin_instances" "this" {}

locals {
  sso_instance_arn  = tolist(data.aws_ssoadmin_instances.this.arns)[0]
  identity_store_id = tolist(data.aws_ssoadmin_instances.this.identity_store_ids)[0]
}

resource "aws_identitystore_user" "admin" {
  for_each          = var.admins
  identity_store_id = local.identity_store_id
  user_name         = each.key
  display_name      = "${each.value.given_name} ${each.value.family_name}"
  name {
    given_name  = each.value.given_name
    family_name = each.value.family_name
  }
  emails {
    value   = each.value.email
    primary = true
  }
}

# Admin in the management and workload accounts, four-hour sessions.
resource "aws_ssoadmin_permission_set" "admin" {
  name             = "TrovatoAdmin"
  instance_arn     = local.sso_instance_arn
  session_duration = "PT4H"
}

resource "aws_ssoadmin_managed_policy_attachment" "admin" {
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.admin.arn
  managed_policy_arn = "arn:${local.partition}:iam::aws:policy/AdministratorAccess"
}

# Read-only in the log archive: the breach runbook's audit queries.
resource "aws_ssoadmin_permission_set" "auditor" {
  name             = "TrovatoAuditor"
  instance_arn     = local.sso_instance_arn
  session_duration = "PT4H"
}

resource "aws_ssoadmin_managed_policy_attachment" "auditor" {
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.auditor.arn
  managed_policy_arn = "arn:${local.partition}:iam::aws:policy/ReadOnlyAccess"
}

# ReadOnlyAccess has no kms:Decrypt, and every log object is encrypted with
# the log archive's key: reading the logs needs it, through S3 only.
resource "aws_ssoadmin_permission_set_inline_policy" "auditor" {
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.auditor.arn
  inline_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid      = "ReadTheLogs"
      Effect   = "Allow"
      Action   = "kms:Decrypt"
      Resource = "arn:${local.partition}:kms:${var.trail_region}:${aws_organizations_account.log_archive.id}:key/*"
      Condition = {
        StringEquals = { "kms:ViaService" = "s3.${var.trail_region}.amazonaws.com" }
      }
    }]
  })
}

locals {
  # The admins are admins here too: envs/management and envs/log-archive are
  # applied from a session in this account (README, step 5), so that after
  # the bootstrap user is deleted no one needs root for routine changes.
  admin_accounts = merge(
    { management = data.aws_caller_identity.current.account_id },
    { prod_eu = aws_organizations_account.prod_eu.id },
    var.account_emails.scratch == "" ? {} : { scratch = aws_organizations_account.scratch[0].id },
  )
  admin_assignments = {
    for pair in setproduct(keys(var.admins), keys(local.admin_accounts)) :
    "${pair[0]}-${pair[1]}" => { user = pair[0], account = local.admin_accounts[pair[1]] }
  }
}

resource "aws_ssoadmin_account_assignment" "admin" {
  for_each           = local.admin_assignments
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.admin.arn
  principal_id       = aws_identitystore_user.admin[each.value.user].user_id
  principal_type     = "USER"
  target_id          = each.value.account
  target_type        = "AWS_ACCOUNT"
  # Identity Center lives in Milan, an opt-in region: it must be on in an
  # account before access to it can be given
  # (https://docs.aws.amazon.com/singlesignon/latest/userguide/regions.html).
  depends_on = [aws_account_region.milan]
}

resource "aws_ssoadmin_account_assignment" "auditor" {
  for_each           = var.admins
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.auditor.arn
  principal_id       = aws_identitystore_user.admin[each.key].user_id
  principal_type     = "USER"
  target_id          = aws_organizations_account.log_archive.id
  target_type        = "AWS_ACCOUNT"
  depends_on         = [aws_account_region.milan]
}

# ---- Billing: an email before the month's bill surprises anyone ----

resource "aws_budgets_budget" "monthly" {
  name         = "trovato-monthly"
  budget_type  = "COST"
  limit_amount = tostring(var.monthly_budget_usd)
  limit_unit   = "USD"
  time_unit    = "MONTHLY"
  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = 80
    threshold_type             = "PERCENTAGE"
    notification_type          = "FORECASTED"
    subscriber_email_addresses = var.billing_emails
  }
  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = 100
    threshold_type             = "PERCENTAGE"
    notification_type          = "ACTUAL"
    subscriber_email_addresses = var.billing_emails
  }
}

# ---- Alerts for this account (decision 7) ----
# Root use, IAM, the organization's policies, Identity Center and the
# organization trail: in us-east-1 (IAM, Organizations, sign-in), the home
# region (Identity Center) and the trail's region. Guardrail policies do not
# apply to the management account, so these are its only watch.

locals {
  management_operators = [
    "arn:${local.partition}:sts::${data.aws_caller_identity.current.account_id}:assumed-role/AWSReservedSSO_${aws_ssoadmin_permission_set.admin.name}_*/*",
    # Identity Center provisioning its own roles in every account.
    "arn:${local.partition}:sts::${data.aws_caller_identity.current.account_id}:assumed-role/AWSServiceRoleForSSO/*",
    # The bootstrap user, until README step 5 deletes it.
    "arn:${local.partition}:iam::${data.aws_caller_identity.current.account_id}:user/trovato-bootstrap",
  ]
}

module "alerts_global" {
  source = "../../modules/alerts"
  providers = {
    aws = aws.global
  }
  name                   = "trovato-management"
  account_id             = data.aws_caller_identity.current.account_id
  global                 = true
  operator_role_patterns = local.management_operators
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}

module "alerts_home" {
  source                 = "../../modules/alerts"
  name                   = "trovato-management"
  account_id             = data.aws_caller_identity.current.account_id
  global                 = false
  operator_role_patterns = local.management_operators
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}

module "alerts_trail" {
  source = "../../modules/alerts"
  providers = {
    aws = aws.trail
  }
  name                   = "trovato-management"
  account_id             = data.aws_caller_identity.current.account_id
  global                 = false
  operator_role_patterns = local.management_operators
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}
