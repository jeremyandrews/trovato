# BG74: rds.force_ssl declares the apply method AWS keeps for it, so the plan
# does not replace the parameter on every run. Mocked provider, no AWS call.

mock_provider "aws" {
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:kms:eu-south-1:123456789012:key/00000000-0000-0000-0000-000000000000" }
  }
}

override_resource {
  target = aws_db_instance.this
  values = {
    arn                = "arn:aws:rds:eu-south-1:123456789012:db:mock"
    master_user_secret = [{ secret_arn = "arn:aws:secretsmanager:eu-south-1:123456789012:secret:mock", kms_key_id = "mock", secret_status = "active" }]
  }
}

variables {
  name                     = "trovato"
  vpc_id                   = "vpc-0123456789abcdef0"
  subnet_ids               = ["subnet-a", "subnet-b", "subnet-c"]
  client_security_group_id = "sg-0123456789abcdef0"
  instance_class           = "db.t4g.medium"
  multi_az                 = true
}

run "force_ssl" {
  command = plan

  assert {
    condition     = one([for p in aws_db_parameter_group.this.parameter : p.apply_method if p.name == "rds.force_ssl"]) == "pending-reboot"
    error_message = "rds.force_ssl must carry apply_method pending-reboot"
  }
  assert {
    condition     = one([for p in aws_db_parameter_group.this.parameter : p.value if p.name == "rds.force_ssl"]) == "1"
    error_message = "rds.force_ssl must stay 1"
  }
}
