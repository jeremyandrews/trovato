# The Trovato hosting network's first region install: Milan, with copies in Frankfurt
# (docs/design/production-hosting.md, decision 1).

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
    tags = { Project = "trovato", Environment = "eu-south-1-prod", ManagedBy = "opentofu" }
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
    tags = { Project = "trovato", Environment = "eu-south-1-prod", ManagedBy = "opentofu" }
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
    tags = { Project = "trovato", Environment = "eu-south-1-prod", ManagedBy = "opentofu" }
  }
}

module "install" {
  source = "../../modules/install"
  providers = {
    aws        = aws
    aws.copy   = aws.copy
    aws.global = aws.global
  }
  name                 = "trovato"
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

# The two default routes already exist in prod (they were inline routes of the
# route tables); this adopts them as aws_route resources. Delete these blocks
# once the apply that imports them has run.
import {
  to = module.install.module.network.aws_route.public_default
  id = "rtb-0bfacc4557f7598d8_0.0.0.0/0"
}

import {
  to = module.install.module.network.aws_route.private_default
  id = "rtb-07e9ca6b500580717_0.0.0.0/0"
}
