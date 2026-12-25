# One region install (decision 1): its network, cluster, database, cache,
# shared resources, sites, backups, mail, CI roles and alerts. Applied by an
# environment (envs/eu-south-1-prod, envs/scratch); a second region is
# another environment calling this module with other variables.

data "aws_caller_identity" "current" {}
data "aws_region" "current" {}
data "aws_partition" "current" {}

locals {
  account_id = data.aws_caller_identity.current.account_id
  region     = data.aws_region.current.region
  partition  = data.aws_partition.current.partition
  # Who may operate: the admins' Identity Center role, and the role the
  # management account bootstraps through. Their sessions are expected to
  # change IAM (morning items, not pages) and they are on every bucket's
  # allow list so an apply can read what it manages.
  operator_role_arn_patterns = [
    "arn:${local.partition}:iam::${local.account_id}:role/aws-reserved/sso.amazonaws.com/*AWSReservedSSO_${var.admin_permission_set}_*",
    "arn:${local.partition}:iam::${local.account_id}:role/OrganizationAccountAccessRole",
  ]
  operator_session_patterns = [
    "arn:${local.partition}:sts::${local.account_id}:assumed-role/AWSReservedSSO_${var.admin_permission_set}_*/*",
    "arn:${local.partition}:sts::${local.account_id}:assumed-role/OrganizationAccountAccessRole/*",
    # Identity Center provisioning the admins' role.
    "arn:${local.partition}:sts::${local.account_id}:assumed-role/AWSServiceRoleForSSO/*",
  ]
  # The drills' roles (modules/drills), by name: the module needs the sites,
  # and the sites' buckets need the role.
  drill_restore_role_arn = "arn:${local.partition}:iam::${local.account_id}:role/${var.name}-drill-restore"
  drill_session_patterns = ["arn:${local.partition}:sts::${local.account_id}:assumed-role/${var.name}-drill-restore/*"]
  release_repository     = "jeremyandrews/trovato"
}

# The admins' Identity Center role in this account, for cluster access. It
# exists once envs/management has assigned the permission set.
data "aws_iam_roles" "admins" {
  name_regex  = "AWSReservedSSO_${var.admin_permission_set}_.*"
  path_prefix = "/aws-reserved/sso.amazonaws.com/"
}

module "network" {
  source           = "../network"
  name             = var.name
  region           = local.region
  account_id       = local.account_id
  cidr             = var.vpc_cidr
  logs_kms_key_arn = module.shared.logs_kms_key_arn
}

module "eks" {
  source              = "../eks"
  name                = var.name
  account_id          = local.account_id
  kubernetes_version  = var.kubernetes_version
  subnet_ids          = module.network.private_subnet_ids
  public_access_cidrs = var.admin_cidrs
  # The role's own ARN, path included: an access entry's role ARN "can
  # include a path" (unlike the old aws-auth ConfigMap), and without it the
  # ARN names no role
  # (https://docs.aws.amazon.com/eks/latest/userguide/creating-access-entries.html).
  admin_role_arns  = sort(data.aws_iam_roles.admins.arns)
  logs_kms_key_arn = module.shared.logs_kms_key_arn
}

module "database" {
  source                   = "../database"
  name                     = var.name
  vpc_id                   = module.network.vpc_id
  subnet_ids               = module.network.private_subnet_ids
  client_security_group_id = module.eks.cluster_security_group_id
  instance_class           = local.size.db_instance_class
  multi_az                 = local.size.db_multi_az
  deletion_protection      = !var.scratch
}

module "cache" {
  source                   = "../cache"
  name                     = var.name
  vpc_id                   = module.network.vpc_id
  subnet_ids               = module.network.private_subnet_ids
  client_security_group_id = module.eks.cluster_security_group_id
  node_type                = local.size.cache_node_type
  nodes                    = local.size.cache_nodes
}

module "shared" {
  source = "../shared"
  providers = {
    aws      = aws
    aws.copy = aws.copy
  }
  name                      = var.name
  region                    = local.region
  account_id                = local.account_id
  vpc_id                    = module.network.vpc_id
  private_subnet_ids        = module.network.private_subnet_ids
  cluster_name              = module.eks.name
  cluster_security_group_id = module.eks.cluster_security_group_id
  pod_identity_trust_policy = module.eks.pod_identity_trust_policy
  db_master_secret_arn      = module.database.master_secret_arn
  db_kms_key_arn            = module.database.kms_key_arn
  cloudflare_ipv4           = var.cloudflare_ipv4
  cloudflare_ipv6           = var.cloudflare_ipv6
  origin_checker_cidrs      = var.origin_checker_cidrs
  nat_public_ip             = module.network.nat_public_ip
  scratch                   = var.scratch
}

module "site" {
  source   = "../site"
  for_each = var.sites
  providers = {
    aws      = aws
    aws.copy = aws.copy
  }
  name                        = var.name
  site                        = each.key
  hostnames                   = each.value.hostnames
  region                      = local.region
  account_id                  = local.account_id
  cluster_name                = module.eks.name
  pod_identity_trust_policy   = module.eks.pod_identity_trust_policy
  files_kms_key_arn           = module.shared.files_kms_key_arn
  files_copy_kms_key_arn      = module.shared.files_copy_kms_key_arn
  secrets_kms_key_arn         = module.shared.secrets_kms_key_arn
  external_secrets_role_arn   = module.shared.external_secrets_role_arn
  shared_secret_arns          = [for n in values(module.shared.shared_secret_names) : "arn:${local.partition}:secretsmanager:${local.region}:${local.account_id}:secret:${n}-*"]
  efs_id                      = module.shared.efs_id
  extra_bucket_principal_arns = concat(local.operator_role_arn_patterns, [local.drill_restore_role_arn])
  scratch                     = var.scratch
}

module "backup" {
  source = "../backup"
  providers = {
    aws      = aws
    aws.copy = aws.copy
  }
  name          = var.name
  resource_arns = [module.database.arn]
  scratch       = var.scratch
}

# SES, only when a site mails over it (ses_enabled, off by default): mail goes
# through Postmark (decision 6 (part 3)).
module "mail" {
  source          = "../mail"
  count           = var.ses_enabled ? 1 : 0
  name            = var.name
  sending_domains = distinct([for s in values(var.sites) : s.mail_domain])
  nat_public_ip   = module.network.nat_public_ip
  smtp_user_name  = "${var.name}-ses-smtp"
}

moved {
  from = module.mail
  to   = module.mail[0]
}

module "github_oidc" {
  source = "../github-oidc"
  name   = var.name
  # Each site's repository pushes its own images; Trovato's own also copies
  # each release here (docker-publish.yml, job ecr).
  push_access = {
    for repo in distinct(concat([local.release_repository], [for s in values(var.sites) : s.github_repository])) :
    repo => concat(
      [for k, s in var.sites : module.site[k].repository_arn if s.github_repository == repo],
      repo == local.release_repository ? module.releases.repository_arns : [],
    )
  }
}

# Trovato's releases and builder images, so that a deploy needs neither GitHub
# nor GHCR (decision 9 (part 3)).
module "releases" {
  source      = "../releases"
  name        = var.name
  kms_key_arn = module.shared.files_kms_key_arn
  scratch     = var.scratch
}

# GuardDuty: the detector stays on in both profiles (CloudTrail, VPC flow and
# DNS analysis); the per-service protections are launch-only extras.
resource "aws_guardduty_detector" "this" {
  enable                       = true
  finding_publishing_frequency = "FIFTEEN_MINUTES"
}

resource "aws_guardduty_detector_feature" "protection" {
  for_each    = toset(["S3_DATA_EVENTS", "EKS_AUDIT_LOGS", "RDS_LOGIN_EVENTS", "RUNTIME_MONITORING"])
  detector_id = aws_guardduty_detector.this.id
  name        = each.value
  status      = local.size.guardduty_protected ? "ENABLED" : "DISABLED"
  # AWS reports the EC2 and Fargate agent settings too (always DISABLED here:
  # no instances outside EKS, no Fargate); undeclared, every plan removes them.
  dynamic "additional_configuration" {
    for_each = each.value == "RUNTIME_MONITORING" ? {
      EKS_ADDON_MANAGEMENT         = local.size.guardduty_protected ? "ENABLED" : "DISABLED"
      EC2_AGENT_MANAGEMENT         = "DISABLED"
      ECS_FARGATE_AGENT_MANAGEMENT = "DISABLED"
    } : {}
    content {
      name   = additional_configuration.key
      status = additional_configuration.value
    }
  }
}

module "alerts_home" {
  source                 = "../alerts"
  name                   = var.name
  account_id             = local.account_id
  global                 = false
  guardduty              = true
  operator_role_patterns = local.operator_session_patterns
  drill_role_patterns    = local.drill_session_patterns
  smtp_user_name         = one(module.mail[*].smtp_user_name)
  page_emails            = var.page_emails
  day_emails             = length(var.day_emails) > 0 ? var.day_emails : var.morning_emails
  morning_emails         = var.morning_emails
}

# What AWS itself says of the database, the cache, the backups and the file
# copies: alarms that need neither the cluster nor Grafana (decision 11 (part 3)).
module "observability" {
  source                     = "../observability"
  name                       = var.name
  region                     = local.region
  topic_arns                 = module.alerts_home.topic_arns
  db_identifier              = module.database.identifier
  db_storage_gb              = module.database.allocated_storage_gb
  backup_vault_name          = module.backup.vault_name
  cache_replication_group_id = module.cache.replication_group_id
  cache_nodes                = local.size.cache_nodes
  file_buckets = {
    for k in keys(var.sites) : k => {
      bucket  = module.site[k].bucket
      replica = module.site[k].replica_bucket
      rule    = module.site[k].replication_rule_id
    }
  }
  external_secrets_role_arn = module.shared.external_secrets_role_arn
  secrets_kms_key_arn       = module.shared.secrets_kms_key_arn
  scratch                   = var.scratch
}

module "alerts_global" {
  source = "../alerts"
  providers = {
    aws = aws.global
  }
  name                   = var.name
  account_id             = local.account_id
  global                 = true
  operator_role_patterns = local.operator_session_patterns
  drill_role_patterns    = local.drill_session_patterns
  smtp_user_name         = one(module.mail[*].smtp_user_name)
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}

# The copy region holds the locked backup copies, the file replicas and
# their keys: their changes are watched there.
module "alerts_copy" {
  source = "../alerts"
  providers = {
    aws = aws.copy
  }
  name                   = var.name
  account_id             = local.account_id
  global                 = false
  operator_role_patterns = local.operator_session_patterns
  drill_role_patterns    = local.drill_session_patterns
  smtp_user_name         = one(module.mail[*].smtp_user_name)
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}

# The monthly restore and failover drills (decisions 10 and 20 (part 3)).
module "drills" {
  source                    = "../drills"
  name                      = var.name
  region                    = local.region
  account_id                = local.account_id
  cluster_name              = module.eks.name
  cluster_arn               = module.eks.arn
  pod_identity_trust_policy = module.eks.pod_identity_trust_policy
  external_secrets_role_arn = module.shared.external_secrets_role_arn
  database = {
    arn                 = module.database.arn
    kms_key_arn         = module.database.kms_key_arn
    subnet_group_arn    = module.database.subnet_group.arn
    parameter_group_arn = module.database.parameter_group.arn
  }
  cache_replication_group_arn = module.cache.arn
  file_bucket_arns            = [for k in keys(var.sites) : "arn:${local.partition}:s3:::${module.site[k].bucket}"]
  files_kms_key_arn           = module.shared.files_kms_key_arn
  secrets_kms_key_arn         = module.shared.secrets_kms_key_arn
  site_db_secret_arns = [
    for k in keys(var.sites) : "arn:${local.partition}:secretsmanager:${local.region}:${local.account_id}:secret:${var.name}/${k}/db-*"
  ]
  morning_topic_arn  = module.alerts_home.morning_topic_arn
  topics_kms_key_arn = module.alerts_home.kms_key_arn
  zone_subnet_arns   = module.network.private_subnet_arns
  scratch            = var.scratch
}
