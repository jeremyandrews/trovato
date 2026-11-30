output "install" {
  description = "Everything the scripts read: tofu -chdir=deploy/aws/envs/eu-south-1-prod output -json install"
  value       = module.install
}
