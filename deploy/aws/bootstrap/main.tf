# Applied once, in the management account, with local state: the bucket and
# KMS key every environment's state lives in (decision 13). Then this
# directory's own state is moved into the bucket (README, step 2).
#
# The bucket is versioned (a bad apply's state can be brought back), KMS
# encrypted, never public, TLS only, and the key also encrypts every
# environment's state inside the file (OpenTofu state encryption), so a copied
# state file reads as nothing without kms:Decrypt on this key. This
# directory's own state is not encrypted inside: it holds the bucket and the
# key and no secret.

terraform {
  required_version = ">= 1.10"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.74"
    }
  }
}

provider "aws" {
  region = var.region
  default_tags {
    tags = { Project = "trovato", Environment = "bootstrap", ManagedBy = "opentofu" }
  }
}

data "aws_caller_identity" "current" {}

resource "aws_kms_key" "state" {
  description             = "trovato: OpenTofu state"
  enable_key_rotation     = true
  deletion_window_in_days = 30
  policy                  = data.aws_iam_policy_document.state_key.json
}

resource "aws_kms_alias" "state" {
  name          = "alias/trovato-tofu-state"
  target_key_id = aws_kms_key.state.key_id
}

# Accepted: no server access logs. Every read and write of state is by an
# operator's session, recorded by the organization trail.
#trivy:ignore:AVD-AWS-0089
resource "aws_s3_bucket" "state" {
  bucket = "trovato-tofu-state-${data.aws_caller_identity.current.account_id}"
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_s3_bucket_versioning" "state" {
  bucket = aws_s3_bucket.state.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_public_access_block" "state" {
  bucket                  = aws_s3_bucket.state.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "state" {
  bucket = aws_s3_bucket.state.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "state" {
  bucket = aws_s3_bucket.state.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm     = "aws:kms"
      kms_master_key_id = aws_kms_key.state.arn
    }
    bucket_key_enabled = true
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "state" {
  bucket = aws_s3_bucket.state.id
  rule {
    id     = "old-versions"
    status = "Enabled"
    filter {}
    noncurrent_version_expiration {
      noncurrent_days = 365
    }
  }
  depends_on = [aws_s3_bucket_versioning.state]
}

resource "aws_s3_bucket_policy" "state" {
  bucket     = aws_s3_bucket.state.id
  policy     = data.aws_iam_policy_document.state_bucket.json
  depends_on = [aws_s3_bucket_public_access_block.state]
}

# ---- Who may use the state ----
# This account's own principals through IAM (the key policy delegates to it),
# and, once the accounts exist, each member account's admins (their Identity
# Center role) for that account's own environment only: envs/eu-south-1-prod
# and envs/scratch are applied from a session in their own account. A scratch
# session cannot read or write production's state.

data "aws_partition" "current" {}

locals {
  partition = data.aws_partition.current.partition
  # account id => its state, e.g. { "222233334444" = "eu-south-1-prod" }
  member_state = var.organization_id == "" ? {} : var.member_state
}

data "aws_iam_policy_document" "state_key" {
  statement {
    sid       = "ThisAccount"
    actions   = ["kms:*"]
    resources = ["*"]
    principals {
      type        = "AWS"
      identifiers = ["arn:${local.partition}:iam::${data.aws_caller_identity.current.account_id}:root"]
    }
  }
  # The key encrypts every environment's state, so it cannot be split by
  # prefix; S3 keeps each account to its own objects (below).
  dynamic "statement" {
    for_each = local.member_state
    content {
      sid       = "Admins${statement.key}"
      actions   = ["kms:Encrypt", "kms:Decrypt", "kms:GenerateDataKey", "kms:DescribeKey"]
      resources = ["*"]
      principals {
        type        = "AWS"
        identifiers = ["arn:${local.partition}:iam::${statement.key}:root"]
      }
      condition {
        test     = "StringEquals"
        variable = "aws:PrincipalOrgID"
        values   = [var.organization_id]
      }
      condition {
        test     = "ArnLike"
        variable = "aws:PrincipalArn"
        values   = ["arn:${local.partition}:iam::${statement.key}:role/aws-reserved/sso.amazonaws.com/*AWSReservedSSO_${var.admin_permission_set}_*"]
      }
    }
  }
}

data "aws_iam_policy_document" "state_bucket" {
  statement {
    sid       = "TlsOnly"
    effect    = "Deny"
    actions   = ["s3:*"]
    resources = [aws_s3_bucket.state.arn, "${aws_s3_bucket.state.arn}/*"]
    principals {
      type        = "*"
      identifiers = ["*"]
    }
    condition {
      test     = "Bool"
      variable = "aws:SecureTransport"
      values   = ["false"]
    }
  }
  dynamic "statement" {
    for_each = local.member_state
    content {
      sid       = "Objects${statement.key}"
      actions   = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
      resources = ["${aws_s3_bucket.state.arn}/${statement.value}/*"]
      principals {
        type        = "AWS"
        identifiers = ["arn:${local.partition}:iam::${statement.key}:root"]
      }
      condition {
        test     = "ArnLike"
        variable = "aws:PrincipalArn"
        values   = ["arn:${local.partition}:iam::${statement.key}:role/aws-reserved/sso.amazonaws.com/*AWSReservedSSO_${var.admin_permission_set}_*"]
      }
    }
  }
  dynamic "statement" {
    for_each = local.member_state
    content {
      sid       = "List${statement.key}"
      actions   = ["s3:ListBucket"]
      resources = [aws_s3_bucket.state.arn]
      principals {
        type        = "AWS"
        identifiers = ["arn:${local.partition}:iam::${statement.key}:root"]
      }
      condition {
        test     = "ArnLike"
        variable = "aws:PrincipalArn"
        values   = ["arn:${local.partition}:iam::${statement.key}:role/aws-reserved/sso.amazonaws.com/*AWSReservedSSO_${var.admin_permission_set}_*"]
      }
      condition {
        test     = "StringLike"
        variable = "s3:prefix"
        values   = ["${statement.value}/*"]
      }
    }
  }
}
