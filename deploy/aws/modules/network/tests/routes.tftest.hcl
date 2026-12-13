# BG74: the route tables own no inline routes, so routes AWS adds on its own
# (GuardDuty's) are left alone; the default routes are aws_route resources.
# Planned against a mocked provider: no credentials, no AWS call.

mock_provider "aws" {
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-south-1a", "eu-south-1b", "eu-south-1c"] }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:logs:eu-south-1:123456789012:log-group:mock" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::123456789012:role/mock" }
  }
}

variables {
  name             = "trovato"
  region           = "eu-south-1"
  account_id       = "123456789012"
  logs_kms_key_arn = "arn:aws:kms:eu-south-1:123456789012:key/00000000-0000-0000-0000-000000000000"
}

run "default_routes" {
  command = apply

  assert {
    condition     = length(aws_route_table.public.route) == 0
    error_message = "the public route table has an inline route"
  }
  assert {
    condition     = length(aws_route_table.private.route) == 0
    error_message = "the private route table has an inline route"
  }
  assert {
    condition     = aws_route.public_default.destination_cidr_block == "0.0.0.0/0"
    error_message = "the public default route is not for 0.0.0.0/0"
  }
  assert {
    condition     = aws_route.public_default.route_table_id == aws_route_table.public.id && aws_route.public_default.gateway_id == aws_internet_gateway.this.id
    error_message = "the public default route does not target the internet gateway"
  }
  assert {
    condition     = aws_route.private_default.destination_cidr_block == "0.0.0.0/0"
    error_message = "the private default route is not for 0.0.0.0/0"
  }
  assert {
    condition     = aws_route.private_default.route_table_id == aws_route_table.private.id && aws_route.private_default.nat_gateway_id == aws_nat_gateway.this.id
    error_message = "the private default route does not target the NAT gateway"
  }
}
