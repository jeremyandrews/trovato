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

# Account emails: plus addresses on one mailbox work (README, step 3).
resource "aws_organizations_account" "log_archive" {
  name              = "trovato-log-archive"
  email             = var.account_emails.log_archive
  parent_id         = aws_organizations_organizational_unit.security.id
  close_on_deletion = false
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_organizations_account" "prod_eu" {
  name              = "trovato-prod-eu"
  email             = var.account_emails.prod_eu
  parent_id         = aws_organizations_organizational_unit.workloads.id
  close_on_deletion = false
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_organizations_account" "scratch" {
  count             = var.account_emails.scratch == "" ? 0 : 1
  name              = "trovato-scratch"
  email             = var.account_emails.scratch
  parent_id         = aws_organizations_organizational_unit.workloads.id
  close_on_deletion = true
}

# Member accounts have no root password or access key at all: root tasks
# are done from here, for one task at a time (centralized root access,
# https://docs.aws.amazon.com/IAM/latest/UserGuide/id_root-user.html#id_root-user-access-management).
resource "aws_iam_organizations_features" "root" {
  enabled_features = ["RootCredentialsManagement", "RootSessions"]
  depends_on       = [aws_organizations_organization.this]
}

# ---- Guardrails for every member account ----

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
  # out. Any root use pages (modules/alerts).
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
}

resource "aws_ssoadmin_account_assignment" "auditor" {
  for_each           = var.admins
  instance_arn       = local.sso_instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.auditor.arn
  principal_id       = aws_identitystore_user.admin[each.key].user_id
  principal_type     = "USER"
  target_id          = aws_organizations_account.log_archive.id
  target_type        = "AWS_ACCOUNT"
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

# Root sign-in to this account pages like any other (decision 7).
module "alerts_global" {
  source     = "../../modules/alerts"
  name       = "trovato-management"
  account_id = data.aws_caller_identity.current.account_id
  global     = true
  operator_role_patterns = [
    "arn:${local.partition}:sts::${data.aws_caller_identity.current.account_id}:assumed-role/AWSReservedSSO_*/*",
  ]
  page_emails    = var.page_emails
  morning_emails = var.morning_emails
}
