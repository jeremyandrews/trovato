# A throwaway copy of the production install, in its own account, for trying
# a change or an upgrade before production. Destroyed with one command
# (README, The scratch environment).

provider "aws" {
  region              = "eu-south-1"
  allowed_account_ids = [var.account_id]
  dynamic "assume_role" {
    for_each = var.assume_role_arn == null ? [] : [var.assume_role_arn]
    content {
      role_arn = assume_role.value
    }
  }
  default_tags {
    tags = { Project = "trovato", Environment = "scratch", ManagedBy = "opentofu" }
  }
}

provider "aws" {
  alias               = "copy"
  region              = "eu-central-1"
  allowed_account_ids = [var.account_id]
  dynamic "assume_role" {
    for_each = var.assume_role_arn == null ? [] : [var.assume_role_arn]
    content {
      role_arn = assume_role.value
    }
  }
  default_tags {
    tags = { Project = "trovato", Environment = "scratch", ManagedBy = "opentofu" }
  }
}

# IAM, STS and console sign-in events reach EventBridge in us-east-1 only.
provider "aws" {
  alias               = "global"
  region              = "us-east-1"
  allowed_account_ids = [var.account_id]
  dynamic "assume_role" {
    for_each = var.assume_role_arn == null ? [] : [var.assume_role_arn]
    content {
      role_arn = assume_role.value
    }
  }
  default_tags {
    tags = { Project = "trovato", Environment = "scratch", ManagedBy = "opentofu" }
  }
}

module "install" {
  source = "../../modules/install"
  providers = {
    aws        = aws
    aws.copy   = aws.copy
    aws.global = aws.global
  }
  name                 = "trovato-scratch"
  scratch              = true
  profile              = var.profile
  db_transition        = var.db_transition
  sites                = var.sites
  ses_enabled          = var.ses_enabled
  admin_cidrs          = var.admin_cidrs
  cloudflare_ipv4      = var.cloudflare_ipv4
  cloudflare_ipv6      = var.cloudflare_ipv6
  origin_checker_cidrs = var.origin_checker_cidrs
  page_emails          = var.page_emails
  kubernetes_version   = var.kubernetes_version
  morning_emails       = var.morning_emails
  day_emails           = var.day_emails
}
