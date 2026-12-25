# BG74: GuardDuty's RUNTIME_MONITORING declares every additional
# configuration AWS reports, so the plan does not remove EC2 and Fargate agent
# management on every run. The whole install is planned against mocked
# providers (no credentials, no AWS call).

mock_provider "aws" {
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-south-1a", "eu-south-1b", "eu-south-1c"] }
  }
  mock_resource "aws_sns_topic" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sns_topic/mock" }
  }
  mock_resource "aws_cloudwatch_event_rule" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_event_rule/mock" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_role/mock" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_kms_key/mock" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_s3_bucket/mock" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_log_group/mock" }
  }
  mock_resource "aws_efs_file_system" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_efs_file_system/mock" }
  }
  mock_resource "aws_backup_vault" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_vault/mock" }
  }
  mock_resource "aws_iam_policy" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_policy/mock" }
  }
  mock_resource "aws_sqs_queue" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sqs_queue/mock" }
  }
  mock_resource "aws_db_instance" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_db_instance/mock" }
  }
  mock_resource "aws_elasticache_replication_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_elasticache_replication_group/mock" }
  }
  mock_resource "aws_ecr_repository" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_ecr_repository/mock" }
  }
  mock_resource "aws_iam_openid_connect_provider" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_openid_connect_provider/mock" }
  }
  mock_resource "aws_subnet" {
    defaults = { arn = "arn:aws:ec2:eu-south-1:123456789012:subnet/subnet-mock" }
  }
  mock_resource "aws_eip" {
    defaults = { public_ip = "192.0.2.20" }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_secretsmanager_secret/mock" }
  }
  mock_resource "aws_backup_plan" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_plan/mock" }
  }
  mock_resource "aws_eks_cluster" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_eks_cluster/mock" }
  }
  mock_resource "aws_cloudtrail" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudtrail/mock" }
  }
}
mock_provider "aws" {
  alias = "copy"
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-south-1a", "eu-south-1b", "eu-south-1c"] }
  }
  mock_resource "aws_sns_topic" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sns_topic/mock" }
  }
  mock_resource "aws_cloudwatch_event_rule" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_event_rule/mock" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_role/mock" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_kms_key/mock" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_s3_bucket/mock" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_log_group/mock" }
  }
  mock_resource "aws_efs_file_system" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_efs_file_system/mock" }
  }
  mock_resource "aws_backup_vault" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_vault/mock" }
  }
  mock_resource "aws_iam_policy" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_policy/mock" }
  }
  mock_resource "aws_sqs_queue" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sqs_queue/mock" }
  }
  mock_resource "aws_db_instance" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_db_instance/mock" }
  }
  mock_resource "aws_elasticache_replication_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_elasticache_replication_group/mock" }
  }
  mock_resource "aws_ecr_repository" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_ecr_repository/mock" }
  }
  mock_resource "aws_iam_openid_connect_provider" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_openid_connect_provider/mock" }
  }
  mock_resource "aws_subnet" {
    defaults = { arn = "arn:aws:ec2:eu-south-1:123456789012:subnet/subnet-mock" }
  }
  mock_resource "aws_eip" {
    defaults = { public_ip = "192.0.2.20" }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_secretsmanager_secret/mock" }
  }
  mock_resource "aws_backup_plan" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_plan/mock" }
  }
  mock_resource "aws_eks_cluster" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_eks_cluster/mock" }
  }
  mock_resource "aws_cloudtrail" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudtrail/mock" }
  }
}
mock_provider "aws" {
  alias = "global"
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-south-1a", "eu-south-1b", "eu-south-1c"] }
  }
  mock_resource "aws_sns_topic" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sns_topic/mock" }
  }
  mock_resource "aws_cloudwatch_event_rule" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_event_rule/mock" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_role/mock" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_kms_key/mock" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_s3_bucket/mock" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudwatch_log_group/mock" }
  }
  mock_resource "aws_efs_file_system" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_efs_file_system/mock" }
  }
  mock_resource "aws_backup_vault" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_vault/mock" }
  }
  mock_resource "aws_iam_policy" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_policy/mock" }
  }
  mock_resource "aws_sqs_queue" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_sqs_queue/mock" }
  }
  mock_resource "aws_db_instance" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_db_instance/mock" }
  }
  mock_resource "aws_elasticache_replication_group" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_elasticache_replication_group/mock" }
  }
  mock_resource "aws_ecr_repository" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_ecr_repository/mock" }
  }
  mock_resource "aws_iam_openid_connect_provider" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_iam_openid_connect_provider/mock" }
  }
  mock_resource "aws_subnet" {
    defaults = { arn = "arn:aws:ec2:eu-south-1:123456789012:subnet/subnet-mock" }
  }
  mock_resource "aws_eip" {
    defaults = { public_ip = "192.0.2.20" }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_secretsmanager_secret/mock" }
  }
  mock_resource "aws_backup_plan" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_backup_plan/mock" }
  }
  mock_resource "aws_eks_cluster" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_eks_cluster/mock" }
  }
  mock_resource "aws_cloudtrail" {
    defaults = { arn = "arn:aws:mock:eu-south-1:123456789012:aws_cloudtrail/mock" }
  }
}

# The mail module's DKIM output indexes a nested block a mock cannot fill.
override_module {
  target = module.mail
  outputs = {
    smtp_user_name = "mock"
    dkim_records   = []
  }
}

override_resource {
  target = module.database.aws_db_instance.this
  values = {
    arn                = "arn:aws:rds:eu-south-1:123456789012:db:mock"
    master_user_secret = [{ secret_arn = "arn:aws:secretsmanager:eu-south-1:123456789012:secret:mock", kms_key_id = "mock", secret_status = "active" }]
  }
}

variables {
  name            = "trovato"
  admin_cidrs     = ["192.0.2.10/32"]
  cloudflare_ipv4 = ["173.245.48.0/20"]
  cloudflare_ipv6 = ["2400:cb00::/32"]
  page_emails     = ["page@example.com"]
  morning_emails  = ["morning@example.com"]
  sites = {
    trovato-rs = {
      hostnames         = ["trovato.rs"]
      mail_domain       = "trovato.rs"
      github_repository = "example/site"
      redis_db          = 0
    }
  }
}

run "launch" {
  command = plan
  variables {
    profile = "launch"
  }

  assert {
    condition = {
      for c in aws_guardduty_detector_feature.protection["RUNTIME_MONITORING"].additional_configuration :
      c.name => c.status
      } == {
      EKS_ADDON_MANAGEMENT         = "ENABLED"
      EC2_AGENT_MANAGEMENT         = "DISABLED"
      ECS_FARGATE_AGENT_MANAGEMENT = "DISABLED"
    }
    error_message = "RUNTIME_MONITORING (launch) must declare EKS ENABLED, EC2 and Fargate DISABLED"
  }
}

run "sleep" {
  command = plan
  variables {
    profile = "sleep"
  }

  assert {
    condition = {
      for c in aws_guardduty_detector_feature.protection["RUNTIME_MONITORING"].additional_configuration :
      c.name => c.status
      } == {
      EKS_ADDON_MANAGEMENT         = "DISABLED"
      EC2_AGENT_MANAGEMENT         = "DISABLED"
      ECS_FARGATE_AGENT_MANAGEMENT = "DISABLED"
    }
    error_message = "RUNTIME_MONITORING (sleep) must declare all three DISABLED"
  }
}

# SES only where it is asked for: no user, no identity and no key to watch.
run "mail_is_not_ses" {
  command = plan

  assert {
    condition     = length(module.mail) == 0 && output.smtp_user_name == null && length(output.dkim_records) == 0
    error_message = "SES must be off by default"
  }
}

run "mail_over_ses" {
  command = plan
  variables {
    ses_enabled = true
  }

  assert {
    condition     = length(module.mail) == 1 && output.smtp_user_name != null
    error_message = "ses_enabled must bring the SES user back"
  }
}
