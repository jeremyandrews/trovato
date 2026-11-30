# CI reaches AWS through GitHub OIDC with short lived roles, never a stored
# key (decision 6). One role per repository, allowed to push to its sites'
# image repositories and nothing else, assumable only from that repository's
# main branch, its release tags, or its `production` environment, for one
# hour.


resource "aws_iam_openid_connect_provider" "github" {
  url            = "https://token.actions.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
}

resource "aws_iam_role" "push" {
  for_each             = var.push_access
  name                 = "${var.name}-ci-${replace(each.key, "/", "-")}"
  max_session_duration = 3600
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Federated = aws_iam_openid_connect_provider.github.arn }
      Action    = "sts:AssumeRoleWithWebIdentity"
      Condition = {
        StringEquals = { "token.actions.githubusercontent.com:aud" = "sts.amazonaws.com" }
        StringLike = {
          "token.actions.githubusercontent.com:sub" = [
            "repo:${each.key}:ref:refs/heads/main",
            "repo:${each.key}:ref:refs/tags/v*",
            "repo:${each.key}:environment:production",
          ]
        }
      }
    }]
  })
}

resource "aws_iam_role_policy" "push" {
  for_each = var.push_access
  name     = "push-images"
  role     = aws_iam_role.push[each.key].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect   = "Allow"
        Action   = "ecr:GetAuthorizationToken"
        Resource = "*"
      },
      {
        Effect = "Allow"
        Action = [
          "ecr:BatchCheckLayerAvailability",
          "ecr:BatchGetImage",
          "ecr:CompleteLayerUpload",
          "ecr:DescribeImages",
          "ecr:GetDownloadUrlForLayer",
          "ecr:InitiateLayerUpload",
          "ecr:PutImage",
          "ecr:UploadLayerPart",
        ]
        Resource = each.value
      },
    ]
  })
}
