# Trovato's own images (decision 9 (part 3)): the releases, and the builder
# that a release can be built from with crates.io and GitHub down. The release
# workflow (.github/workflows/docker-publish.yml) pushes both with the
# repository's CI role; each site's image comes from here or from its own
# repository's workflow.

resource "aws_ecr_repository" "this" {
  for_each             = toset(["release", "builder"])
  name                 = "${var.name}/${each.value}"
  image_tag_mutability = "IMMUTABLE"
  force_delete         = var.scratch
  image_scanning_configuration {
    scan_on_push = true
  }
  encryption_configuration {
    encryption_type = "KMS"
    kms_key         = var.kms_key_arn
  }
}

# Every image here is tagged by the version or by the lock file it is of. A
# release a site runs is in the site's own repository too, with its own rules.
resource "aws_ecr_lifecycle_policy" "this" {
  for_each   = { release = 30, builder = 10 }
  repository = aws_ecr_repository.this[each.key].name
  policy = jsonencode({
    rules = [
      {
        rulePriority = 1
        description  = "Untagged images go after 14 days"
        selection    = { tagStatus = "untagged", countType = "sinceImagePushed", countUnit = "days", countNumber = 14 }
        action       = { type = "expire" }
      },
      {
        rulePriority = 2
        description  = "Keep the last ${each.value}"
        selection    = { tagStatus = "tagged", tagPatternList = ["*"], countType = "imageCountMoreThan", countNumber = each.value }
        action       = { type = "expire" }
      },
    ]
  })
}
