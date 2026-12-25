output "profile" {
  value = var.profile
}

output "web_replicas" {
  description = "What set-profile.sh sets each site's HorizontalPodAutoscaler to."
  value = {
    min = local.size.web_min_replicas
    max = local.size.web_max_replicas
  }
}

output "cluster_name" {
  value = module.eks.name
}

output "node_role_name" {
  value = module.eks.node_role_name
}

output "database_address" {
  value = module.database.address
}

output "database_master_secret_arn" {
  value = module.database.master_secret_arn
}

output "cache_endpoint" {
  value = module.cache.primary_endpoint
}

output "cache_replication_group_id" {
  value = module.cache.replication_group_id
}

output "alb_security_group_id" {
  value = module.shared.alb_security_group_id
}

output "efs_id" {
  value = module.shared.efs_id
}

output "dba_reader_role_arn" {
  value = module.shared.dba_reader_role_arn
}

output "shared_secret_names" {
  value = module.shared.shared_secret_names
}

output "smtp_user_name" {
  description = "Null while SES is off (ses_enabled)."
  value       = one(module.mail[*].smtp_user_name)
}

output "dkim_records" {
  value = flatten(module.mail[*].dkim_records)
}

output "ci_push_role_arns" {
  value = module.github_oidc.push_role_arns
}

output "sites" {
  description = "What add-site.sh renders each site's manifests from."
  value = {
    for k, s in var.sites : k => {
      hostnames              = s.hostnames
      mail_domain            = s.mail_domain
      redis_db               = s.redis_db
      hosted                 = s.hosted
      mail_from              = s.mail_from
      bucket                 = module.site[k].bucket
      replica_bucket         = module.site[k].replica_bucket
      secrets_reader_role    = module.site[k].secrets_reader_role_arn
      secret_names           = module.site[k].secret_names
      repository_url         = module.site[k].repository_url
      efs_access_point_id    = module.site[k].efs_access_point_id
      certificate_arn        = module.site[k].certificate_arn
      certificate_validation = module.site[k].certificate_validation_records
    }
  }
}

output "name" {
  value = var.name
}

output "region" {
  value = local.region
}

output "vpc_cidr" {
  value = var.vpc_cidr
}

output "load_balancer_cidr" {
  description = "The public subnets, where the load balancer is: the only source allowed to the sites' pods."
  value       = module.network.public_cidr
}

output "trusted_proxies" {
  description = "TRUSTED_PROXIES for the sites: the load balancer's subnets and Cloudflare. Not the whole VPC: a pod is not a proxy."
  value       = join(",", concat([module.network.public_cidr], var.cloudflare_ipv4, var.cloudflare_ipv6))
}

output "profiles" {
  description = "The two sizes (profiles.tf), for set-profile.sh to see which steps are done."
  value       = local.profiles
}

output "drills" {
  description = "What setup-drills.sh gives the monthly jobs."
  value = {
    bucket              = module.drills.bucket
    fis_templates       = module.drills.fis_templates
    load_token_secret   = module.drills.load_token_secret_name
    secrets_reader_role = module.drills.secrets_reader_role
    ops_repository_url  = module.drills.ops_repository_url
    morning_topic_arn   = module.alerts_home.morning_topic_arn
    cluster_arn         = module.eks.arn
    db_identifier       = module.database.identifier
    db_subnet_group     = module.database.subnet_group.name
    db_parameter_group  = module.database.parameter_group.name
    db_security_group   = module.database.security_group.id
  }
}

output "observability" {
  description = "What setup-observability.sh gives the metrics collector."
  value = {
    secret_name         = module.observability.secret_name
    secrets_reader_role = module.observability.secrets_reader_role
  }
}

output "release_repositories" {
  description = "Trovato's own images: release and builder (README, Releases)."
  value       = module.releases.repository_urls
}
