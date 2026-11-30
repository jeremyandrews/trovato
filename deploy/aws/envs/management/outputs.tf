output "organization_id" {
  value = aws_organizations_organization.this.id
}

output "management_account_id" {
  value = data.aws_caller_identity.current.account_id
}

output "log_archive_account_id" {
  value = aws_organizations_account.log_archive.id
}

output "prod_account_id" {
  value = aws_organizations_account.prod_eu.id
}

output "scratch_account_id" {
  value = one(aws_organizations_account.scratch[*].id)
}
