## Members sign in again after they close the browser

**Who this affects:** every site with accounts. The session cookie now ends
when the browser closes. Until now the browser kept it for 24 hours.

**What to do:** nothing. Nobody is signed out by the upgrade. A member who wants
to stay signed in ticks **Remember me** at sign in, which did nothing before and
now keeps the cookie for 24 hours after their last visit. The server still ends
a session after 24 hours without use.
