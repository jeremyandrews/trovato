Permission checks for every principal now go through one pure model.

`UserContext::can` and `PermissionService::user_has_permission` ask the same
function (`permission_model`): a principal holds what its roles grant, narrowed
by its token's scope, and only an administrator and the background principal
bypass the role table. Property tests prove the result never exceeds the roles
intersected with the token scope, and a route walk checks that an anonymous
client and a read only token are refused on every write route unless the site
granted the permission. A few inline "administrator or has the permission"
checks became `can`. No permission names change and no migration.
