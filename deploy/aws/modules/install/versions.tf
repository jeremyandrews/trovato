terraform {
  required_version = ">= 1.10"
  required_providers {
    aws = {
      source                = "hashicorp/aws"
      version               = ">= 6.30, < 7.0"
      configuration_aliases = [aws.copy, aws.global]
    }
  }
}
