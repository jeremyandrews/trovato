terraform {
  required_version = ">= 1.10"
  required_providers {
    grafana = {
      source  = "grafana/grafana"
      version = "~> 5.3"
    }
  }

  # Remote state in the management account's state bucket (deploy/aws/bootstrap),
  # locked with S3's own lock file. The variables come from
  # deploy/aws/state.tfvars, which bootstrap writes.
  backend "s3" {
    bucket       = var.state_bucket
    key          = "observability/terraform.tfstate"
    region       = var.state_region
    encrypt      = true
    kms_key_id   = var.state_kms_key_arn
    use_lockfile = true
  }

  # State and plans are encrypted by OpenTofu itself as well, with a key from
  # KMS: a copy of the state file outside the bucket reads as nothing.
  encryption {
    key_provider "aws_kms" "state" {
      kms_key_id = var.state_kms_key_arn
      region     = var.state_region
      key_spec   = "AES_256"
    }
    method "aes_gcm" "state" {
      keys = key_provider.aws_kms.state
    }
    state {
      method   = method.aes_gcm.state
      enforced = true
    }
    plan {
      method   = method.aes_gcm.state
      enforced = true
    }
  }
}
