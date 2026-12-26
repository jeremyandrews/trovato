# Grafana Cloud (docs/design/production-hosting.md, decision 11): the alert
# rules of rules.yaml, the checks from outside, and who hears about each. It
# runs outside AWS, so an AWS outage still pages. Applied by hand (README,
# Alerts); needs GRAFANA_URL, GRAFANA_AUTH, GRAFANA_SM_URL and
# GRAFANA_SM_ACCESS_TOKEN.

provider "grafana" {}

locals {
  groups = yamldecode(file("${path.module}/rules.yaml")).groups
}

resource "grafana_folder" "trovato" {
  title = "Trovato"
}

# Prometheus' own meaning, built the way Grafana imports Prometheus rules: a
# rule fires for each series its expression returns, whatever the value (0
# included), and no series is no alert.
resource "grafana_rule_group" "rules" {
  for_each         = { for g in local.groups : g.name => g.rules }
  name             = each.key
  folder_uid       = grafana_folder.trovato.uid
  interval_seconds = 60

  dynamic "rule" {
    for_each = each.value
    content {
      name           = rule.value.alert
      for            = try(rule.value.for, "0s")
      condition      = "fires"
      no_data_state  = "OK"
      exec_err_state = "KeepLast"
      labels         = rule.value.labels
      # In Grafana $value is a text about every step: the number is the query's.
      annotations = merge(
        { for k, v in rule.value.annotations : k => replace(v, "$value", "$values.query.Value") },
        { runbook_url = "https://github.com/jeremyandrews/trovato/blob/main/docs/deployment/on-call.md#${lower(rule.value.alert)}" },
      )

      data {
        ref_id         = "query"
        datasource_uid = var.metrics_datasource_uid
        relative_time_range {
          from = 600
          to   = 0
        }
        model = jsonencode({ refId = "query", expr = rule.value.expr, instant = true, range = false })
      }
      data {
        ref_id         = "present"
        datasource_uid = "__expr__"
        relative_time_range {
          from = 0
          to   = 0
        }
        model = jsonencode({ refId = "present", type = "math", expression = "is_number($query) || is_nan($query) || is_inf($query)" })
      }
      data {
        ref_id         = "fires"
        datasource_uid = "__expr__"
        relative_time_range {
          from = 0
          to   = 0
        }
        model = jsonencode({
          refId      = "fires"
          type       = "threshold"
          expression = "present"
          conditions = [{ evaluator = { type = "gt", params = [0] } }]
        })
      }
    }
  }
}

# ---- Who hears about it ----

# Emergency priority: repeats every minute until someone acknowledges it, for
# the three hours Pushover allows, and passes the phone's quiet hours.
resource "grafana_contact_point" "page" {
  name = "page"
  dynamic "pushover" {
    for_each = range(nonsensitive(length(var.pushover_user_keys)))
    content {
      api_token    = var.pushover_app_token
      user_key     = var.pushover_user_keys[pushover.value]
      priority     = 2
      retry        = 60
      expire       = 10800
      ok_priority  = 0
      upload_image = false
    }
  }
}

resource "grafana_contact_point" "morning" {
  name = "morning"
  email {
    addresses    = var.morning_emails
    single_email = true
  }
}

resource "grafana_notification_policy" "this" {
  # Whatever says nothing about itself is a morning item, never a page.
  contact_point   = grafana_contact_point.morning.name
  group_by        = ["alertname"]
  group_wait      = "5m"
  group_interval  = "1h"
  repeat_interval = "1d"

  # One group for everything: an outage that several rules see is one page,
  # and a second one while it lasts comes at most every half hour.
  policy {
    matcher {
      label = "severity"
      match = "="
      value = "page"
    }
    contact_point   = grafana_contact_point.page.name
    group_by        = ["severity"]
    group_wait      = "1m"
    group_interval  = "30m"
    repeat_interval = "3h"
  }
}

# ---- From outside ----

data "grafana_synthetic_monitoring_probes" "public" {}

locals {
  locations = [for l in var.locations : data.grafana_synthetic_monitoring_probes.public.probes[l]]
  ready = {
    # As a visitor, through Cloudflare.
    cloudflare = { target = "https://${var.site_host}/health/ready", headers = [] }
    # The load balancer itself, asked for the same host. Its certificate must
    # verify for that host, so this is the TLS check too.
    origin = { target = "https://${var.origin_host}/health/ready", headers = ["Host: ${var.site_host}"] }
  }
}

resource "grafana_synthetic_monitoring_check" "ready" {
  for_each  = local.ready
  job       = each.key
  target    = each.value.target
  probes    = local.locations
  frequency = 120000
  timeout   = 10000
  settings {
    http {
      method              = "GET"
      headers             = each.value.headers
      valid_status_codes  = [200]
      fail_if_not_ssl     = true
      no_follow_redirects = true
      tls_config {
        server_name = var.site_host
      }
    }
  }
}

resource "grafana_synthetic_monitoring_check" "dns" {
  job       = "dns"
  target    = var.site_host
  probes    = [local.locations[0]]
  frequency = 300000
  timeout   = 10000
  settings {
    dns {
      server        = "8.8.8.8"
      record_type   = "A"
      valid_r_codes = ["NOERROR"]
      validate_answer_rrs {
        fail_if_not_matches_regexp = [".*\\sIN\\sA\\s.*"]
      }
    }
  }
}

output "check_runs_a_month" {
  description = "Of the free tier's 100,000 (730 hours a month)."
  value = sum([for c in concat(values(grafana_synthetic_monitoring_check.ready), [grafana_synthetic_monitoring_check.dns]) :
  length(c.probes) * 730 * 3600000 / c.frequency])
}
