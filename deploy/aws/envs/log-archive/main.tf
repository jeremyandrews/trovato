# The log archive account (decision 7), in Frankfurt: the organization
# trail's bucket and GitHub's audit log stream, under Object Lock. Applied
# with management credentials: the default provider assumes the
# organization's access role in the log archive account, and `management`
# creates the organization trail in the management account.

provider "aws" {
  region              = var.region
  allowed_account_ids = [var.log_archive_account_id]
  assume_role {
    role_arn = "arn:aws:iam::${var.log_archive_account_id}:role/OrganizationAccountAccessRole"
  }
  default_tags {
    tags = { Project = "trovato", Environment = "log-archive", ManagedBy = "opentofu" }
  }
}

provider "aws" {
  alias               = "management"
  region              = var.region
  allowed_account_ids = [var.management_account_id]
  default_tags {
    tags = { Project = "trovato", Environment = "management", ManagedBy = "opentofu" }
  }
}

module "log_archive" {
  source = "../../modules/log-archive"
  providers = {
    aws            = aws
    aws.management = aws.management
  }
  name                  = "trovato"
  log_account_id        = var.log_archive_account_id
  management_account_id = var.management_account_id
  organization_id       = var.organization_id
  github_enterprise     = var.github_enterprise
}

# The log archive's own watch: anything changed in it by anyone but an
# admin arriving from the management account pages, and an admin's changes
# are morning items. IAM and sign-in in us-east-1, the rest here.
provider "aws" {
  alias               = "global"
  region              = "us-east-1"
  allowed_account_ids = [var.log_archive_account_id]
  assume_role {
    role_arn = "arn:aws:iam::${var.log_archive_account_id}:role/OrganizationAccountAccessRole"
  }
  default_tags {
    tags = { Project = "trovato", Environment = "log-archive", ManagedBy = "opentofu" }
  }
}

locals {
  log_archive_operators = [
    "arn:aws:sts::${var.log_archive_account_id}:assumed-role/OrganizationAccountAccessRole/*",
    "arn:aws:sts::${var.log_archive_account_id}:assumed-role/AWSServiceRoleForSSO/*",
  ]
}

module "alerts_global" {
  source = "../../modules/alerts"
  providers = {
    aws = aws.global
  }
  name                   = "trovato-log-archive"
  account_id             = var.log_archive_account_id
  global                 = true
  operator_role_patterns = local.log_archive_operators
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}

module "alerts_home" {
  source                 = "../../modules/alerts"
  name                   = "trovato-log-archive"
  account_id             = var.log_archive_account_id
  global                 = false
  operator_role_patterns = local.log_archive_operators
  page_emails            = var.page_emails
  morning_emails         = var.morning_emails
}
