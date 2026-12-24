# What every site of one region install shares: the keys, the secrets that
# are one per install (Valkey AUTH, SES SMTP), the Pagefind file system, the
# load balancer's security group, the roles External Secrets and database
# administration use, and the registry's pull-through cache.

data "aws_partition" "current" {}

locals {
  partition = data.aws_partition.current.partition
}

# ---- Keys ----

resource "aws_kms_key" "logs" {
  description         = "${var.name}: CloudWatch log groups"
  enable_key_rotation = true
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "Account"
        Effect    = "Allow"
        Principal = { AWS = "arn:${local.partition}:iam::${var.account_id}:root" }
        Action    = "kms:*"
        Resource  = "*"
      },
      {
        Sid       = "CloudWatchLogs"
        Effect    = "Allow"
        Principal = { Service = "logs.${var.region}.amazonaws.com" }
        Action    = ["kms:Encrypt*", "kms:Decrypt*", "kms:ReEncrypt*", "kms:GenerateDataKey*", "kms:Describe*"]
        Resource  = "*"
        Condition = {
          ArnLike = { "kms:EncryptionContext:aws:logs:arn" = "arn:${local.partition}:logs:${var.region}:${var.account_id}:log-group:*" }
        }
      },
    ]
  })
}

resource "aws_kms_alias" "logs" {
  name          = "alias/${var.name}-logs"
  target_key_id = aws_kms_key.logs.key_id
}

resource "aws_kms_key" "files" {
  description         = "${var.name}: site file buckets"
  enable_key_rotation = true
}

resource "aws_kms_alias" "files" {
  name          = "alias/${var.name}-files"
  target_key_id = aws_kms_key.files.key_id
}

resource "aws_kms_key" "files_copy" {
  provider            = aws.copy
  description         = "${var.name}: site file replicas"
  enable_key_rotation = true
  tags                = { TrovatoProtected = var.scratch ? "false" : "true" }
}

resource "aws_kms_alias" "files_copy" {
  provider      = aws.copy
  name          = "alias/${var.name}-files-replica"
  target_key_id = aws_kms_key.files_copy.key_id
}

resource "aws_kms_key" "secrets" {
  description         = "${var.name}: Secrets Manager"
  enable_key_rotation = true
}

resource "aws_kms_alias" "secrets" {
  name          = "alias/${var.name}-secrets"
  target_key_id = aws_kms_key.secrets.key_id
}

# ---- Secrets one per install ----
# Created empty: values are written by deploy/aws/scripts/init-secrets.sh and
# rotation, never by tofu, so no value is ever in state.

resource "aws_secretsmanager_secret" "shared" {
  for_each                = toset(["redis", "mail"])
  name                    = "${var.name}/shared/${each.value}"
  kms_key_id              = aws_kms_key.secrets.arn
  recovery_window_in_days = var.scratch ? 0 : 7
}

# ---- Pagefind index on EFS (decision 5) ----

resource "aws_efs_file_system" "pagefind" {
  creation_token   = "${var.name}-pagefind"
  encrypted        = true
  kms_key_id       = aws_kms_key.files.arn
  performance_mode = "generalPurpose"
  throughput_mode  = "elastic"
  tags             = { Name = "${var.name}-pagefind" }
}

resource "aws_security_group" "efs" {
  name        = "${var.name}-efs"
  description = "NFS from the cluster's nodes only"
  vpc_id      = var.vpc_id
}

resource "aws_vpc_security_group_ingress_rule" "efs_from_cluster" {
  security_group_id            = aws_security_group.efs.id
  description                  = "NFS from EKS nodes"
  referenced_security_group_id = var.cluster_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 2049
  to_port                      = 2049
}

resource "aws_efs_mount_target" "pagefind" {
  count           = length(var.private_subnet_ids)
  file_system_id  = aws_efs_file_system.pagefind.id
  subnet_id       = var.private_subnet_ids[count.index]
  security_groups = [aws_security_group.efs.id]
}

# ---- The load balancer accepts Cloudflare, the external checker and the drills ----
# The Ingress names this group (alb.ingress.kubernetes.io/security-groups),
# and the controller adds the rule from it to the nodes. Cloudflare's ranges
# are https://www.cloudflare.com/ips/ ; README, Updating Cloudflare's ranges.

resource "aws_security_group" "alb" {
  name        = "${var.name}-alb"
  description = "HTTPS from Cloudflare and the external origin checker only"
  vpc_id      = var.vpc_id
}

resource "aws_vpc_security_group_ingress_rule" "alb_v4" {
  for_each          = toset(concat(var.cloudflare_ipv4, var.origin_checker_cidrs))
  security_group_id = aws_security_group.alb.id
  description       = "HTTPS from ${contains(var.cloudflare_ipv4, each.value) ? "Cloudflare" : "the origin checker"}"
  cidr_ipv4         = each.value
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

resource "aws_vpc_security_group_ingress_rule" "alb_v6" {
  for_each          = toset(var.cloudflare_ipv6)
  security_group_id = aws_security_group.alb.id
  description       = "HTTPS from Cloudflare"
  cidr_ipv6         = each.value
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

# The failover drill loads the site at the load balancer, past Cloudflare's
# cache, from a pod: it arrives from the NAT gateway.
resource "aws_vpc_security_group_ingress_rule" "alb_drill" {
  security_group_id = aws_security_group.alb.id
  description       = "HTTPS from the cluster's own drills"
  cidr_ipv4         = "${var.nat_public_ip}/32"
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

resource "aws_vpc_security_group_egress_rule" "alb_to_nodes" {
  security_group_id            = aws_security_group.alb.id
  description                  = "To the pods on the nodes"
  referenced_security_group_id = var.cluster_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 3000
  to_port                      = 3000
}

# ---- External Secrets: the controller assumes one reader role per site ----
# The controller's own role can do nothing but assume the readers; each
# site's SecretStore names its reader, which reads that site's secrets and
# the shared ones only.

resource "aws_iam_role" "external_secrets" {
  name               = "${var.name}-external-secrets"
  assume_role_policy = var.pod_identity_trust_policy
}

resource "aws_iam_role_policy" "external_secrets" {
  name = "assume-site-readers"
  role = aws_iam_role.external_secrets.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = ["sts:AssumeRole", "sts:TagSession"]
      Resource = "arn:${local.partition}:iam::${var.account_id}:role/${var.name}-secrets-*"
    }]
  })
}

resource "aws_eks_pod_identity_association" "external_secrets" {
  cluster_name    = var.cluster_name
  namespace       = "external-secrets"
  service_account = "external-secrets"
  role_arn        = aws_iam_role.external_secrets.arn
}

# Database administration: the add-site Job, which creates a site's database
# and roles. Reads the RDS master secret and the sites' database secrets.
resource "aws_iam_role" "dba_reader" {
  name = "${var.name}-secrets-dba"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = aws_iam_role.external_secrets.arn }
      Action    = ["sts:AssumeRole", "sts:TagSession"]
    }]
  })
}

resource "aws_iam_role_policy" "dba_reader" {
  name = "read-database-secrets"
  role = aws_iam_role.dba_reader.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect = "Allow"
        Action = ["secretsmanager:GetSecretValue", "secretsmanager:DescribeSecret"]
        Resource = [
          var.db_master_secret_arn,
          "arn:${local.partition}:secretsmanager:${var.region}:${var.account_id}:secret:${var.name}/*/db-*",
        ]
      },
      {
        Effect   = "Allow"
        Action   = "kms:Decrypt"
        Resource = [aws_kms_key.secrets.arn, var.db_kms_key_arn]
        Condition = {
          StringEquals = { "kms:ViaService" = "secretsmanager.${var.region}.amazonaws.com" }
        }
      },
    ]
  })
}

# ---- Registry: base images through the account's own registry ----
# ECR Public mirrors Docker's official images (public.ecr.aws/docker/library)
# with the same digests, and needs no credentials, so an emergency build
# pulls `rust` and `debian` from here when Docker Hub is down (decision 9).

resource "aws_ecr_pull_through_cache_rule" "ecr_public" {
  ecr_repository_prefix = "ecr-public"
  upstream_registry_url = "public.ecr.aws"
}
