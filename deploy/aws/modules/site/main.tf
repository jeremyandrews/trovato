# One Trovato site on the platform (ruling 3: the first is trovato.rs, the
# hosted network is another): its own file bucket and Frankfurt replica,
# its own pod role, secrets, image repository, Pagefind directory and
# certificate. Its namespace, database and roles are made by
# deploy/aws/scripts/add-site.sh (README, Adding a site).
#
# One bucket per site, never a prefix in a shared one: the web role lists its
# bucket (S3 answers a missing key 403 without ListBucket), so a shared
# bucket would let each site list the others' key names (decision 5).

locals {
  prefix = "${var.name}-${var.site}"
  # S3 names are global: the account ID keeps them unique.
  bucket  = "${local.prefix}-files-${var.account_id}"
  replica = "${local.prefix}-files-replica-${var.account_id}"
  # The only principals the bucket policy lets in at all.
  allowed_principals = concat(
    [aws_iam_role.web.arn, aws_iam_role.replication.arn],
    var.extra_bucket_principal_arns,
  )
}

# ---- The pod role (EKS Pod Identity, namespace = site, SA trovato) ----

resource "aws_iam_role" "web" {
  name               = "${local.prefix}-web"
  assume_role_policy = var.pod_identity_trust_policy
}

resource "aws_iam_role_policy" "web" {
  name = "files"
  role = aws_iam_role.web.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "Objects"
        Effect   = "Allow"
        Action   = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
        Resource = "${aws_s3_bucket.files.arn}/files/*"
      },
      {
        # Without ListBucket S3 answers a missing key 403, not 404, which
        # Trovato reports as a store failure. One bucket per site, so it
        # lists only its own keys.
        Sid      = "List"
        Effect   = "Allow"
        Action   = "s3:ListBucket"
        Resource = aws_s3_bucket.files.arn
      },
      {
        Sid      = "Key"
        Effect   = "Allow"
        Action   = ["kms:GenerateDataKey", "kms:Decrypt"]
        Resource = var.files_kms_key_arn
        Condition = {
          StringEquals = { "kms:EncryptionContext:aws:s3:arn" = aws_s3_bucket.files.arn }
        }
      },
    ]
  })
}

resource "aws_eks_pod_identity_association" "web" {
  cluster_name    = var.cluster_name
  namespace       = var.site
  service_account = "trovato"
  role_arn        = aws_iam_role.web.arn
}

# ---- Files ----

resource "aws_s3_bucket" "files" {
  bucket        = local.bucket
  force_destroy = var.scratch
}

resource "aws_s3_bucket_public_access_block" "files" {
  bucket                  = aws_s3_bucket.files.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "files" {
  bucket = aws_s3_bucket.files.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_versioning" "files" {
  bucket = aws_s3_bucket.files.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "files" {
  bucket = aws_s3_bucket.files.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm     = "aws:kms"
      kms_master_key_id = var.files_kms_key_arn
    }
    bucket_key_enabled = true
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "files" {
  bucket = aws_s3_bucket.files.id
  rule {
    id     = "versions"
    status = "Enabled"
    filter {}
    noncurrent_version_expiration {
      noncurrent_days = 90
    }
    # Every delete (and every startup check) leaves a marker.
    expiration {
      expired_object_delete_marker = true
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 7
    }
  }
  # The write probe (WRITE_PROBE) writes and deletes a file a minute from each
  # server: about 11,000 versions and markers a day, of use to nobody a day
  # later, and every restore reads the whole list. `days` takes a file a cut
  # off probe left, and the delete markers of that age too.
  rule {
    id     = "write-probe"
    status = "Enabled"
    filter {
      prefix = "files/.trovato-write-check-"
    }
    noncurrent_version_expiration {
      noncurrent_days = 1
    }
    expiration {
      days = 1
    }
  }
  depends_on = [aws_s3_bucket_versioning.files]
}

data "aws_iam_policy_document" "files" {
  statement {
    sid     = "TlsOnly"
    effect  = "Deny"
    actions = ["s3:*"]
    resources = [
      aws_s3_bucket.files.arn,
      "${aws_s3_bucket.files.arn}/*",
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
  # Nobody but the named roles, whatever their IAM policies say. Break-glass
  # admins are on the list through extra_bucket_principal_arns (their
  # Identity Center role, matched by pattern).
  statement {
    sid    = "NamedPrincipalsOnly"
    effect = "Deny"
    not_actions = [
      # Left to account admins so a mistake here can always be undone.
      "s3:GetBucketPolicy",
      "s3:PutBucketPolicy",
      "s3:DeleteBucketPolicy",
    ]
    resources = [
      aws_s3_bucket.files.arn,
      "${aws_s3_bucket.files.arn}/*",
    ]
    principals {
      type        = "*"
      identifiers = ["*"]
    }
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = local.allowed_principals
    }
  }
}

resource "aws_s3_bucket_policy" "files" {
  bucket     = aws_s3_bucket.files.id
  policy     = data.aws_iam_policy_document.files.json
  depends_on = [aws_s3_bucket_public_access_block.files]
}

# ---- The Frankfurt replica (decision 10) ----

resource "aws_s3_bucket" "replica" {
  provider      = aws.copy
  bucket        = local.replica
  force_destroy = var.scratch
}

resource "aws_s3_bucket_public_access_block" "replica" {
  provider                = aws.copy
  bucket                  = aws_s3_bucket.replica.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "replica" {
  provider = aws.copy
  bucket   = aws_s3_bucket.replica.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_versioning" "replica" {
  provider = aws.copy
  bucket   = aws_s3_bucket.replica.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "replica" {
  provider = aws.copy
  bucket   = aws_s3_bucket.replica.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm     = "aws:kms"
      kms_master_key_id = var.files_copy_kms_key_arn
    }
    bucket_key_enabled = true
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "replica" {
  provider = aws.copy
  bucket   = aws_s3_bucket.replica.id
  rule {
    id     = "versions"
    status = "Enabled"
    filter {}
    noncurrent_version_expiration {
      noncurrent_days = 90
    }
    expiration {
      expired_object_delete_marker = true
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 7
    }
  }
  # The write probe (WRITE_PROBE) writes and deletes a file a minute from each
  # server: about 11,000 versions and markers a day, of use to nobody a day
  # later, and every restore reads the whole list. `days` takes a file a cut
  # off probe left, and the delete markers of that age too.
  rule {
    id     = "write-probe"
    status = "Enabled"
    filter {
      prefix = "files/.trovato-write-check-"
    }
    noncurrent_version_expiration {
      noncurrent_days = 1
    }
    expiration {
      days = 1
    }
  }
  depends_on = [aws_s3_bucket_versioning.replica]
}

data "aws_iam_policy_document" "replica" {
  statement {
    sid     = "TlsOnly"
    effect  = "Deny"
    actions = ["s3:*"]
    resources = [
      aws_s3_bucket.replica.arn,
      "${aws_s3_bucket.replica.arn}/*",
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
  statement {
    sid    = "NamedPrincipalsOnly"
    effect = "Deny"
    not_actions = [
      "s3:GetBucketPolicy",
      "s3:PutBucketPolicy",
      "s3:DeleteBucketPolicy",
    ]
    resources = [
      aws_s3_bucket.replica.arn,
      "${aws_s3_bucket.replica.arn}/*",
    ]
    principals {
      type        = "*"
      identifiers = ["*"]
    }
    condition {
      test     = "ArnNotLike"
      variable = "aws:PrincipalArn"
      values   = concat([aws_iam_role.replication.arn], var.extra_bucket_principal_arns)
    }
  }
}

resource "aws_s3_bucket_policy" "replica" {
  provider   = aws.copy
  bucket     = aws_s3_bucket.replica.id
  policy     = data.aws_iam_policy_document.replica.json
  depends_on = [aws_s3_bucket_public_access_block.replica]
}

resource "aws_iam_role" "replication" {
  name = "${local.prefix}-files-replication"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "s3.amazonaws.com" }
      Action    = "sts:AssumeRole"
      Condition = { StringEquals = { "aws:SourceAccount" = var.account_id } }
    }]
  })
}

resource "aws_iam_role_policy" "replication" {
  name = "replicate"
  role = aws_iam_role.replication.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = ["s3:GetReplicationConfiguration", "s3:ListBucket"]
        Resource = aws_s3_bucket.files.arn
      },
      {
        Effect = "Allow"
        Action = [
          "s3:GetObjectVersionForReplication",
          "s3:GetObjectVersionAcl",
          "s3:GetObjectVersionTagging",
        ]
        Resource = "${aws_s3_bucket.files.arn}/*"
      },
      {
        Effect   = "Allow"
        Action   = ["s3:ReplicateObject", "s3:ReplicateDelete", "s3:ReplicateTags"]
        Resource = "${aws_s3_bucket.replica.arn}/*"
      },
      {
        Effect   = "Allow"
        Action   = "kms:Decrypt"
        Resource = var.files_kms_key_arn
        Condition = {
          StringEquals = { "kms:EncryptionContext:aws:s3:arn" = aws_s3_bucket.files.arn }
        }
      },
      {
        Effect   = "Allow"
        Action   = ["kms:Encrypt", "kms:GenerateDataKey"]
        Resource = var.files_copy_kms_key_arn
        Condition = {
          StringEquals = { "kms:EncryptionContext:aws:s3:arn" = aws_s3_bucket.replica.arn }
        }
      },
    ]
  })
}

resource "aws_s3_bucket_replication_configuration" "files" {
  bucket = aws_s3_bucket.files.id
  role   = aws_iam_role.replication.arn
  rule {
    id     = "frankfurt"
    status = "Enabled"
    filter {}
    # S3 leaves delete markers out by default; without them the replica
    # would still hold, and serve, every file ever deleted (decision 10).
    delete_marker_replication {
      status = "Enabled"
    }
    source_selection_criteria {
      sse_kms_encrypted_objects {
        status = "Enabled"
      }
    }
    destination {
      bucket        = aws_s3_bucket.replica.arn
      storage_class = "STANDARD_IA"
      # A file that was not copied is a morning item (modules/observability).
      metrics {
        status = "Enabled"
      }
      encryption_configuration {
        replica_kms_key_id = var.files_copy_kms_key_arn
      }
    }
  }
  depends_on = [aws_s3_bucket_versioning.files, aws_s3_bucket_versioning.replica]
}

# ---- Secrets (created empty; values from init-secrets.sh and rotation) ----

locals {
  secret_names = ["db-app", "db-migrate", "app-keys", "stripe", "cloudflare"]
}

resource "aws_secretsmanager_secret" "site" {
  for_each                = toset(local.secret_names)
  name                    = "${var.name}/${var.site}/${each.value}"
  kms_key_id              = var.secrets_kms_key_arn
  recovery_window_in_days = var.scratch ? 0 : 7
}

# What this site's SecretStore reads with: its own secrets and the shared
# ones, nothing of another site's.
resource "aws_iam_role" "secrets_reader" {
  name = "${var.name}-secrets-${var.site}"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = var.external_secrets_role_arn }
      Action    = ["sts:AssumeRole", "sts:TagSession"]
    }]
  })
}

resource "aws_iam_role_policy" "secrets_reader" {
  name = "read-site-secrets"
  role = aws_iam_role.secrets_reader.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect = "Allow"
        Action = ["secretsmanager:GetSecretValue", "secretsmanager:DescribeSecret"]
        Resource = concat(
          [for s in aws_secretsmanager_secret.site : s.arn],
          var.shared_secret_arns,
        )
      },
      {
        Effect   = "Allow"
        Action   = "kms:Decrypt"
        Resource = var.secrets_kms_key_arn
        Condition = {
          StringEquals = { "kms:ViaService" = "secretsmanager.${var.region}.amazonaws.com" }
        }
      },
    ]
  })
}

# ---- Image repository (decision 9) ----

resource "aws_ecr_repository" "site" {
  name                 = "${var.name}/${var.site}"
  image_tag_mutability = "IMMUTABLE"
  force_delete         = var.scratch
  image_scanning_configuration {
    scan_on_push = true
  }
  encryption_configuration {
    encryption_type = "KMS"
    kms_key         = var.files_kms_key_arn
  }
}

resource "aws_ecr_lifecycle_policy" "site" {
  repository = aws_ecr_repository.site.name
  policy = jsonencode({
    rules = [
      {
        rulePriority = 1
        description  = "Untagged images go after 14 days"
        selection = {
          tagStatus   = "untagged"
          countType   = "sinceImagePushed"
          countUnit   = "days"
          countNumber = 14
        }
        action = { type = "expire" }
      },
      {
        # A known-good image keeps its v* tag, so the next rule alone would
        # expire it once 30 newer releases exist. An image this rule selects
        # cannot be expired by a lower-priority rule
        # (https://docs.aws.amazon.com/AmazonECR/latest/userguide/LifecyclePolicies.html#lp_evaluation_rules),
        # and it expires only past 1,000 known-good images.
        rulePriority = 2
        description  = "Keep every known-good release"
        selection = {
          tagStatus      = "tagged"
          tagPatternList = ["known-good-*"]
          countType      = "imageCountMoreThan"
          countNumber    = 1000
        }
        action = { type = "expire" }
      },
      {
        rulePriority = 3
        description  = "Keep the last 30 release images"
        selection = {
          tagStatus      = "tagged"
          tagPatternList = ["v*"]
          countType      = "imageCountMoreThan"
          countNumber    = 30
        }
        action = { type = "expire" }
      },
    ]
  })
}

# ---- Pagefind directory and certificate ----

resource "aws_efs_access_point" "pagefind" {
  file_system_id = var.efs_id
  posix_user {
    uid = 10001
    gid = 10001
  }
  root_directory {
    path = "/${var.site}"
    creation_info {
      owner_uid   = 10001
      owner_gid   = 10001
      permissions = "0750"
    }
  }
}

# The origin certificate the load balancer presents to Cloudflare (Full
# strict). Validated by the DNS records in the output, added in Cloudflare
# (README, Adding a site).
resource "aws_acm_certificate" "site" {
  domain_name               = var.hostnames[0]
  subject_alternative_names = slice(var.hostnames, 1, length(var.hostnames))
  validation_method         = "DNS"
  lifecycle {
    create_before_destroy = true
  }
}
