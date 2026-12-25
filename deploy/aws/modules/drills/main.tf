# The restore and failover drills (decisions 10 and 20 (part 3)): what the two
# monthly jobs of the namespace trovato-drill may do (kubernetes/drills), the
# bucket a restored copy keeps its files in, the experiments that cut a zone
# off, and the repository of the image the jobs run (deploy/aws/ops).
#
# Each job has a role of its own, and neither can change what the other
# breaks or restores: the restore role writes only instances named drill-* and
# the drill bucket and reads the sites' files; the failover role fails over
# this install's own database and cache, and shifts its own cluster.

data "aws_partition" "current" {}

locals {
  partition = data.aws_partition.current.partition
  bucket    = "${var.name}-drill-files-${var.account_id}"
  rds       = "arn:${local.partition}:rds:${var.region}:${var.account_id}"
  roles     = toset(["restore", "failover"])
  # A message to the morning topic, which is encrypted: both jobs send one
  # when a drill fails.
  report = [
    {
      Sid      = "SayItFailed"
      Effect   = "Allow"
      Action   = "sns:Publish"
      Resource = var.morning_topic_arn
    },
    {
      Sid       = "TopicKey"
      Effect    = "Allow"
      Action    = ["kms:GenerateDataKey", "kms:Decrypt"]
      Resource  = var.topics_kms_key_arn
      Condition = { StringEquals = { "kms:ViaService" = "sns.${var.region}.amazonaws.com" } }
    },
  ]
}

resource "aws_iam_role" "drill" {
  for_each           = local.roles
  name               = "${var.name}-drill-${each.key}"
  assume_role_policy = var.pod_identity_trust_policy
}

resource "aws_eks_pod_identity_association" "drill" {
  for_each        = local.roles
  cluster_name    = var.cluster_name
  namespace       = "trovato-drill"
  service_account = "${each.key}-drill"
  role_arn        = aws_iam_role.drill[each.key].arn
}

# ---- The restore drill ----

resource "aws_iam_role_policy" "restore" {
  name = "restore-beside-the-site"
  role = aws_iam_role.drill["restore"].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(local.report, [
      {
        # A describe names no instance of its own.
        Sid      = "SeeInstances"
        Effect   = "Allow"
        Action   = "rds:DescribeDBInstances"
        Resource = "*"
      },
      {
        Sid    = "RestoreToADrillInstance"
        Effect = "Allow"
        Action = "rds:RestoreDBInstanceToPointInTime"
        Resource = [
          var.database.arn,
          "${local.rds}:db:drill-*",
          "${local.rds}:auto-backup:*",
          "${local.rds}:og:default:*",
          var.database.subnet_group_arn,
          var.database.parameter_group_arn,
        ]
      },
      {
        # The tag the drill makes its copy with, and nothing else about it.
        Sid       = "TagTheDrillInstance"
        Effect    = "Allow"
        Action    = "rds:AddTagsToResource"
        Resource  = "${local.rds}:db:drill-*"
        Condition = { StringEquals = { "aws:RequestTag/trovato:drill" = "restore" }, "ForAllValues:StringEquals" = { "aws:TagKeys" = ["trovato:drill"] } }
      },
      {
        # Never the site's own instance, whose name does not start with drill-,
        # nor another of that name that no drill made.
        Sid       = "DeleteTheDrillInstance"
        Effect    = "Allow"
        Action    = "rds:DeleteDBInstance"
        Resource  = "${local.rds}:db:drill-*"
        Condition = { StringEquals = { "aws:ResourceTag/trovato:drill" = "restore" } }
      },
      {
        Sid       = "DatabaseKey"
        Effect    = "Allow"
        Action    = ["kms:CreateGrant", "kms:DescribeKey"]
        Resource  = var.database.kms_key_arn
        Condition = { StringEquals = { "kms:ViaService" = "rds.${var.region}.amazonaws.com" } }
      },
      {
        Sid      = "ReadTheSitesFiles"
        Effect   = "Allow"
        Action   = ["s3:ListBucketVersions", "s3:GetObject", "s3:GetObjectVersion"]
        Resource = concat(var.file_bucket_arns, [for b in var.file_bucket_arns : "${b}/files/*"])
      },
      {
        Sid      = "TheDrillsOwnFiles"
        Effect   = "Allow"
        Action   = ["s3:ListBucket", "s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
        Resource = [aws_s3_bucket.files.arn, "${aws_s3_bucket.files.arn}/*"]
      },
      {
        Sid      = "ReadWithTheFilesKey"
        Effect   = "Allow"
        Action   = "kms:Decrypt"
        Resource = var.files_kms_key_arn
        Condition = {
          StringEquals = { "kms:EncryptionContext:aws:s3:arn" = concat(var.file_bucket_arns, [aws_s3_bucket.files.arn]) }
        }
      },
      {
        Sid       = "WriteWithTheFilesKey"
        Effect    = "Allow"
        Action    = "kms:GenerateDataKey"
        Resource  = var.files_kms_key_arn
        Condition = { StringEquals = { "kms:EncryptionContext:aws:s3:arn" = aws_s3_bucket.files.arn } }
      },
    ])
  })
}

# The restored copy's files, for the hours of a drill. Not versioned and not
# logged: every object is a copy of a version the site's own bucket keeps, and
# the drill empties it; the lifecycle does if the drill could not.
#trivy:ignore:AVD-AWS-0089
#trivy:ignore:AVD-AWS-0090
resource "aws_s3_bucket" "files" {
  bucket        = local.bucket
  force_destroy = true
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
    id     = "a-day-at-most"
    status = "Enabled"
    filter {}
    expiration {
      days = 1
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 1
    }
  }
}

# The site's files are here for hours: the same two rules as their own bucket.
resource "aws_s3_bucket_policy" "files" {
  bucket = aws_s3_bucket.files.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "TlsOnly"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:*"
        Resource  = [aws_s3_bucket.files.arn, "${aws_s3_bucket.files.arn}/*"]
        Condition = { Bool = { "aws:SecureTransport" = "false" } }
      },
      {
        # Objects only: the bucket itself stays manageable by an operator.
        Sid       = "TheDrillOnly"
        Effect    = "Deny"
        Principal = "*"
        Action    = ["s3:GetObject", "s3:PutObject"]
        Resource  = "${aws_s3_bucket.files.arn}/*"
        Condition = { ArnNotEquals = { "aws:PrincipalArn" = aws_iam_role.drill["restore"].arn } }
      },
    ]
  })
  depends_on = [aws_s3_bucket_public_access_block.files]
}

# ---- The failover drills ----

resource "aws_iam_role_policy" "failover" {
  name = "fail-over-this-install"
  role = aws_iam_role.drill["failover"].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(local.report, [
      {
        Sid      = "SeeWhatIsThere"
        Effect   = "Allow"
        Action   = ["rds:DescribeDBInstances", "elasticache:DescribeReplicationGroups"]
        Resource = "*"
      },
      {
        Sid      = "FailTheDatabaseOver"
        Effect   = "Allow"
        Action   = "rds:RebootDBInstance"
        Resource = var.database.arn
      },
      {
        Sid      = "FailTheCacheOver"
        Effect   = "Allow"
        Action   = "elasticache:TestFailover"
        Resource = var.cache_replication_group_arn
      },
      {
        # The actions' resource types name load balancers alone, so the
        # cluster is named by the condition
        # (https://docs.aws.amazon.com/service-authorization/latest/reference/list_arc-zonal-shift.html).
        Sid       = "ShiftThisCluster"
        Effect    = "Allow"
        Action    = ["arc-zonal-shift:StartZonalShift", "arc-zonal-shift:CancelZonalShift"]
        Resource  = "*"
        Condition = { StringEquals = { "arc-zonal-shift:ResourceIdentifier" = var.cluster_arn } }
      },
      {
        Sid    = "CutAZoneOff"
        Effect = "Allow"
        Action = "fis:StartExperiment"
        Resource = concat(
          [for t in aws_fis_experiment_template.zone : "arn:${local.partition}:fis:${var.region}:${var.account_id}:experiment-template/${t.id}"],
          ["arn:${local.partition}:fis:${var.region}:${var.account_id}:experiment/*"],
        )
      },
      {
        Sid      = "FollowAndStopIt"
        Effect   = "Allow"
        Action   = ["fis:GetExperiment", "fis:StopExperiment"]
        Resource = "arn:${local.partition}:fis:${var.region}:${var.account_id}:experiment/*"
      },
    ])
  })
}

# One experiment a zone: its private subnet loses all traffic in and out for
# six minutes, as a zone that fails does, and gets it back by itself. The
# instances cannot be stopped instead: EKS Auto Mode's are managed, and refuse
# it.
resource "aws_fis_experiment_template" "zone" {
  for_each    = var.zone_subnet_arns
  description = "${var.name}: ${each.key} cut off for six minutes (failover drill)"
  role_arn    = aws_iam_role.fis.arn

  # The action ends by itself, and the drill stops it when it ends early.
  stop_condition {
    source = "none"
  }

  action {
    name      = "cut-off"
    action_id = "aws:network:disrupt-connectivity"
    parameter {
      key   = "duration"
      value = "PT6M"
    }
    parameter {
      key   = "scope"
      value = "all"
    }
    target {
      key   = "Subnets"
      value = "zone"
    }
  }

  target {
    name           = "zone"
    resource_type  = "aws:ec2:subnet"
    selection_mode = "ALL"
    resource_arns  = [each.value]
  }

  tags = { Name = "${var.name}-cut-off-${each.key}" }
}

# FIS works through its service linked role, which this makes, so that the
# drill's own role never needs to make a role.
resource "aws_iam_service_linked_role" "fis" {
  aws_service_name = "fis.amazonaws.com"
}

resource "aws_iam_role" "fis" {
  name = "${var.name}-drill-fis"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "fis.amazonaws.com" }
      Action    = "sts:AssumeRole"
      Condition = { StringEquals = { "aws:SourceAccount" = var.account_id } }
    }]
  })
}

# AWS's own policy for its network actions: it changes only network ACLs FIS
# itself tagged.
resource "aws_iam_role_policy_attachment" "fis" {
  role       = aws_iam_role.fis.name
  policy_arn = "arn:${local.partition}:iam::aws:policy/service-role/AWSFaultInjectionSimulatorNetworkAccess"
}

# ---- The jobs' secrets: the sites' database roles, and the load's token ----

resource "aws_secretsmanager_secret" "load_token" {
  name                    = "${var.name}/drill/load-token"
  kms_key_id              = var.secrets_kms_key_arn
  recovery_window_in_days = var.scratch ? 0 : 7
}

resource "aws_iam_role" "secrets_reader" {
  name = "${var.name}-secrets-drill"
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
  name = "read-drill-secrets"
  role = aws_iam_role.secrets_reader.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = ["secretsmanager:GetSecretValue", "secretsmanager:DescribeSecret"]
        Resource = concat(var.site_db_secret_arns, [aws_secretsmanager_secret.load_token.arn])
      },
      {
        Effect    = "Allow"
        Action    = "kms:Decrypt"
        Resource  = var.secrets_kms_key_arn
        Condition = { StringEquals = { "kms:ViaService" = "secretsmanager.${var.region}.amazonaws.com" } }
      },
    ]
  })
}

# ---- The jobs' image (deploy/aws/ops/Dockerfile) ----

resource "aws_ecr_repository" "ops" {
  name                 = "${var.name}/ops"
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

resource "aws_ecr_lifecycle_policy" "ops" {
  repository = aws_ecr_repository.ops.name
  policy = jsonencode({
    rules = [{
      rulePriority = 1
      description  = "Keep the last 10"
      selection    = { tagStatus = "any", countType = "imageCountMoreThan", countNumber = 10 }
      action       = { type = "expire" }
    }]
  })
}
