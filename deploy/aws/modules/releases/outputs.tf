output "repository_arns" {
  value = [for r in aws_ecr_repository.this : r.arn]
}

output "repository_urls" {
  description = "release and builder."
  value       = { for k, r in aws_ecr_repository.this : k => r.repository_url }
}
