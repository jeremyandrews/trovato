# What an apply would make, against a made up Grafana.
mock_provider "grafana" {
  mock_data "grafana_synthetic_monitoring_probes" {
    defaults = { probes = { Frankfurt = 1, Paris = 2 } }
  }
}

variables {
  state_bucket       = "b"
  state_region       = "eu-south-1"
  state_kms_key_arn  = "k"
  site_host          = "example.org"
  origin_host        = "k8s-x.eu-south-1.elb.amazonaws.com"
  pushover_app_token = "app"
  pushover_user_keys = ["one", "two"]
  morning_emails     = ["ops@example.org"]
}

run "rules_and_routes" {
  command = plan

  assert {
    condition = alltrue(flatten([for g in grafana_rule_group.rules : [for r in g.rule :
    contains(["page", "morning"], r.labels["severity"]) && r.condition == "fires" && r.no_data_state == "OK"]]))
    error_message = "a rule with no severity, or one that fires on no data"
  }
  # Each rule of the file, and exactly these on a phone.
  assert {
    condition     = sort(flatten([for g in grafana_rule_group.rules : [for r in g.rule : r.name if r.labels["severity"] == "page"]])) == sort(["WritesFailing", "SiteDown", "WriteProbeFailing", "OriginDown", "DnsFailing"])
    error_message = "the rules that page changed: decision 11 and docs/deployment/on-call.md name them"
  }
  assert {
    condition     = length(flatten([for g in grafana_rule_group.rules : [for r in g.rule : r.name]])) == length(flatten([for g in yamldecode(file("rules.yaml")).groups : g.rules]))
    error_message = "a rule of rules.yaml is missing"
  }
  assert {
    condition     = length(grafana_contact_point.page.pushover) == 2 && alltrue([for p in grafana_contact_point.page.pushover : p.priority == 2 && p.retry >= 30 && p.expire <= 10800])
    error_message = "a page must repeat until acknowledged, on every admin's phone"
  }
  assert {
    condition     = grafana_notification_policy.this.contact_point == "morning" && one(grafana_notification_policy.this.policy).contact_point == "page"
    error_message = "only severity=page may reach a phone"
  }
  assert {
    condition     = output.check_runs_a_month <= 100000
    error_message = "more check runs than Grafana's free tier has"
  }
}

run "nobody_to_page" {
  command = plan
  variables {
    pushover_user_keys = []
  }
  expect_failures = [var.pushover_user_keys]
}
