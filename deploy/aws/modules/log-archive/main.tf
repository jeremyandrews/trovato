# The log archive (decision 7): CloudTrail for the whole organization and
# GitHub's audit log stream, in a member account that no production role can
# reach, in buckets under S3 Object Lock in compliance mode. Within the
# retention nobody, the account's root user included, can delete or overwrite
# a log object (AWS Security Reference Architecture, Log Archive account).
#
# Applied with the default provider in the log-archive account and the
# `management` provider in the management account, where the organization
# trail must live.

data "aws_partition" "current" {}
data "aws_region" "current" {}

locals {
  partition  = data.aws_partition.current.partition
  region     = data.aws_region.current.region
  trail_name = "${var.name}-organization"
  trail_arn  = "arn:${local.partition}:cloudtrail:${local.region}:${var.management_account_id}:trail/${local.trail_name}"
  buckets = {
    cloudtrail = "${var.name}-cloudtrail-${var.log_account_id}"
    github     = "${var.name}-github-audit-${var.log_account_id}"
  }
}

resource "aws_kms_key" "logs" {
  description         = "${var.name}: organization audit logs"
  enable_key_rotation = true
  tags                = { TrovatoProtected = "true" }
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "LogAccount"
        Effect    = "Allow"
        Principal = { AWS = "arn:${local.partition}:iam::${var.log_account_id}:root" }
        Action    = "kms:*"
        Resource  = "*"
      },
      {
        Sid       = "CloudTrailEncrypts"
        Effect    = "Allow"
        Principal = { Service = "cloudtrail.amazonaws.com" }
        Action    = ["kms:GenerateDataKey*", "kms:DescribeKey"]
        Resource  = "*"
        Condition = {
          StringEquals = { "aws:SourceArn" = local.trail_arn }
          StringLike   = { "kms:EncryptionContext:aws:cloudtrail:arn" = "arn:${local.partition}:cloudtrail:*:${var.management_account_id}:trail/*" }
        }
      },
    ]
  })
}

resource "aws_kms_alias" "logs" {
  name          = "alias/${var.name}-audit-logs"
  target_key_id = aws_kms_key.logs.key_id
}

# Accepted: no server access logs for the log buckets themselves. Writes are
# by CloudTrail and GitHub only, reads are by the auditors' role in this
# account, every one of which CloudTrail records as a management or data
# event; access logs would be a third bucket logging the second.
#trivy:ignore:AVD-AWS-0089
#trivy:ignore:AVD-AWS-0163
resource "aws_s3_bucket" "logs" {
  for_each            = local.buckets
  bucket              = each.value
  object_lock_enabled = true
}

resource "aws_s3_bucket_object_lock_configuration" "logs" {
  for_each = aws_s3_bucket.logs
  bucket   = each.value.id
  rule {
    default_retention {
      mode = "COMPLIANCE"
      days = var.retention_days
    }
  }
}

resource "aws_s3_bucket_versioning" "logs" {
  for_each = aws_s3_bucket.logs
  bucket   = each.value.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_public_access_block" "logs" {
  for_each                = aws_s3_bucket.logs
  bucket                  = each.value.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "logs" {
  for_each = aws_s3_bucket.logs
  bucket   = each.value.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "logs" {
  for_each = aws_s3_bucket.logs
  bucket   = each.value.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm     = "aws:kms"
      kms_master_key_id = aws_kms_key.logs.arn
    }
    bucket_key_enabled = true
  }
}

# Objects past their lock are cheaper in Glacier, and go after five years.
resource "aws_s3_bucket_lifecycle_configuration" "logs" {
  for_each = aws_s3_bucket.logs
  bucket   = each.value.id
  rule {
    id     = "age"
    status = "Enabled"
    filter {}
    transition {
      days          = var.retention_days
      storage_class = "GLACIER_IR"
    }
    expiration {
      days = 1825
    }
    noncurrent_version_expiration {
      noncurrent_days = var.retention_days
    }
  }
  depends_on = [aws_s3_bucket_versioning.logs]
}

data "aws_iam_policy_document" "cloudtrail" {
  statement {
    sid       = "TrailAcl"
    actions   = ["s3:GetBucketAcl"]
    resources = [aws_s3_bucket.logs["cloudtrail"].arn]
    principals {
      type        = "Service"
      identifiers = ["cloudtrail.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceArn"
      values   = [local.trail_arn]
    }
  }
  statement {
    sid     = "TrailWrites"
    actions = ["s3:PutObject"]
    resources = [
      "${aws_s3_bucket.logs["cloudtrail"].arn}/AWSLogs/${var.management_account_id}/*",
      "${aws_s3_bucket.logs["cloudtrail"].arn}/AWSLogs/${var.organization_id}/*",
    ]
    principals {
      type        = "Service"
      identifiers = ["cloudtrail.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceArn"
      values   = [local.trail_arn]
    }
    condition {
      test     = "StringEquals"
      variable = "s3:x-amz-acl"
      values   = ["bucket-owner-full-control"]
    }
  }
  statement {
    sid     = "TlsOnly"
    effect  = "Deny"
    actions = ["s3:*"]
    resources = [
      aws_s3_bucket.logs["cloudtrail"].arn,
      "${aws_s3_bucket.logs["cloudtrail"].arn}/*",
    ]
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
}

resource "aws_s3_bucket_policy" "cloudtrail" {
  bucket     = aws_s3_bucket.logs["cloudtrail"].id
  policy     = data.aws_iam_policy_document.cloudtrail.json
  depends_on = [aws_s3_bucket_public_access_block.logs]
}

# Accepted: no CloudWatch Logs copy. EventBridge receives the trail's events
# for the alerts without it (modules/alerts), and the copy would cost about
# $0.50 a GB to search what Athena reads from the bucket.
#trivy:ignore:AVD-AWS-0162
resource "aws_cloudtrail" "organization" {
  provider                      = aws.management
  name                          = local.trail_name
  s3_bucket_name                = aws_s3_bucket.logs["cloudtrail"].id
  kms_key_id                    = aws_kms_key.logs.arn
  is_organization_trail         = true
  is_multi_region_trail         = true
  include_global_service_events = true
  enable_log_file_validation    = true

  advanced_event_selector {
    name = "Management events"
    field_selector {
      field  = "eventCategory"
      equals = ["Management"]
    }
  }

  # S3 data events for every Trovato bucket (files, replicas, drill): who
  # read, wrote or deleted which file, from where. Not the log buckets
  # themselves: each delivery would be recorded and delivered again, without
  # end (https://docs.aws.amazon.com/awscloudtrail/latest/userguide/logging-data-events-with-cloudtrail.html).
  advanced_event_selector {
    name = "Trovato bucket data events"
    field_selector {
      field  = "eventCategory"
      equals = ["Data"]
    }
    field_selector {
      field  = "resources.type"
      equals = ["AWS::S3::Object"]
    }
    field_selector {
      field           = "resources.ARN"
      starts_with     = [for p in var.data_event_bucket_prefixes : "arn:${local.partition}:s3:::${p}"]
      not_starts_with = [for b in local.buckets : "arn:${local.partition}:s3:::${b}/"]
    }
  }

  depends_on = [aws_s3_bucket_policy.cloudtrail]
}

# ---- GitHub audit log streaming (git events kept by GitHub 7 days only) ----
# GitHub Enterprise Cloud streams to S3 authenticating with OIDC: no key.
# https://docs.github.com/en/enterprise-cloud@latest/admin/monitoring-activity-in-your-enterprise/reviewing-audit-logs-for-your-enterprise/streaming-the-audit-log-for-your-enterprise

resource "aws_iam_openid_connect_provider" "github_audit" {
  count          = var.github_enterprise == "" ? 0 : 1
  url            = "https://oidc-configuration.audit-log.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
}

resource "aws_iam_role" "github_audit" {
  count = var.github_enterprise == "" ? 0 : 1
  name  = "${var.name}-github-audit-stream"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Federated = aws_iam_openid_connect_provider.github_audit[0].arn }
      Action    = "sts:AssumeRoleWithWebIdentity"
      Condition = {
        StringEquals = {
          "oidc-configuration.audit-log.githubusercontent.com:aud" = "sts.amazonaws.com"
          "oidc-configuration.audit-log.githubusercontent.com:sub" = "https://github.com/${var.github_enterprise}"
        }
      }
    }]
  })
}

resource "aws_iam_role_policy" "github_audit" {
  count = var.github_enterprise == "" ? 0 : 1
  name  = "write-audit-log"
  role  = aws_iam_role.github_audit[0].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = "s3:PutObject"
        Resource = "${aws_s3_bucket.logs["github"].arn}/*"
      },
      {
        Effect   = "Allow"
        Action   = ["kms:GenerateDataKey", "kms:Encrypt"]
        Resource = aws_kms_key.logs.arn
      },
    ]
  })
}

data "aws_iam_policy_document" "github" {
  statement {
    sid     = "TlsOnly"
    effect  = "Deny"
    actions = ["s3:*"]
    resources = [
      aws_s3_bucket.logs["github"].arn,
      "${aws_s3_bucket.logs["github"].arn}/*",
    ]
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
}

resource "aws_s3_bucket_policy" "github" {
  bucket     = aws_s3_bucket.logs["github"].id
  policy     = data.aws_iam_policy_document.github.json
  depends_on = [aws_s3_bucket_public_access_block.logs]
}

# Who may read the logs: the log account's own Identity Center auditors.
# No role in any production account has any permission here.
