"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, Out, PageHead, Section } from "./sheet";
import {
	createCommand,
	GROUPS,
	LIVE_DEMOS,
	templateRepoUrl,
} from "../lib/examples-content";

// Example apps. The templates are real create-pylon templates (run the create
// command and pick one). The live demos are deployed apps. Do not link a demo
// that you cannot stand behind. Keep this list in sync with the
// TEMPLATE_REGISTRY in pylon's packages/create-pylon/bin/create-pylon.js.

function slugOf(label: string): string {
	return label.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
}

export function ExamplesView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn} current="/developers/examples">
			<PageHead
				crumbs={[{ href: "/developers", label: "Developers" }, { label: "Examples" }]}
				title="Templates and live demos"
				lede="Create any of these apps with one command. Then read the schema, the policies, the functions, and the React client in one project."
			>
				<InstallBar
					methods={[{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" }]}
				/>
			</PageHead>

			<Section
				id="live"
				title="Live demos"
				caption="Real Pylon apps on Stack0 Cloud. You can open them without an account."
			>
				<div className="links">
					{LIVE_DEMOS.map((ex) => (
						<a key={ex.name} className="row-link" href={ex.live}>
							<strong>{ex.name.toLowerCase()}</strong>
							<span className="arrow">↗</span>
							<span>{ex.blurb}</span>
							<span className="tag">
								{ex.template ? `template: ${ex.template} · ` : ""}
								{ex.shows.join(" · ")}
							</span>
						</a>
					))}
				</div>
			</Section>

			{GROUPS.map((group) => (
				<Section key={group.label} id={slugOf(group.label)} title={group.label} caption={group.blurb}>
					<div className="rows spec">
						{group.items.map((ex) => (
							<div className="row" key={ex.name}>
								{ex.template ? (
									<a href={templateRepoUrl(ex.template)}>
										{ex.name.toLowerCase()}
										<span className="arrow">↗</span>
									</a>
								) : (
									<span>{ex.name.toLowerCase()}</span>
								)}
								<p>{ex.blurb}</p>
								<span className="dim">{ex.shows.join(" · ")}</span>
								{ex.template ? <code>{createCommand(ex.template)}</code> : null}
							</div>
						))}
					</div>
				</Section>
			))}

			<Section
				id="source"
				title="Source"
				caption="The starter templates and the example apps are on GitHub. They are MIT licensed."
			>
				<div className="links">
					<a className="row-link" href="https://github.com/pylonsync/pylon-templates">
						<strong>pylon-templates</strong>
						<span className="arrow">↗</span>
						<span>The source of every starter template.</span>
					</a>
					<Link className="row-link" href="/skill">
						<strong>claude skill</strong>
						<span className="arrow">→</span>
						<span>Set up the skill so your agent writes Pylon that compiles.</span>
					</Link>
				</div>
				<p className="foot">
					<span>each template name opens its source.</span>
					<Out href="https://github.com/pylonsync/pylon-examples">example apps</Out>
				</p>
			</Section>
		</MarketingShell>
	);
}
