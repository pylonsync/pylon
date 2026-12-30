/**
 * End the session on the server, which then opens the sign-in page. A form,
 * because `/studio/logout` ends a session only for a POST from this site.
 */
export function signOut() {
	const form = document.createElement("form");
	form.method = "POST";
	form.action = "/studio/logout";
	document.body.append(form);
	form.submit();
}
