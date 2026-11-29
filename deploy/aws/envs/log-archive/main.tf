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
