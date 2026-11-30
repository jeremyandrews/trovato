output "push_role_arns" {
  description = "Set as AWS_ROLE_ARN in each repository's release workflow (a role ARN is not a secret)."
  value       = { for repo, role in aws_iam_role.push : repo => role.arn }
}
