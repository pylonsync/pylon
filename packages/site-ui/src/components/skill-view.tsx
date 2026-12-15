"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, PageHead, Section } from "./sheet";

const INSTALL_CMD = "npx skills add pylonsync/pylon-skills";

const TEACHES = [
	"The schema model: entity(), field.*, indexes, migrations",
	"Row-level policies and the access-rule expression language",
	"Server functions: query / mutation / action with validators",
	"The React client: db.useQuery, rooms, file uploads",
	"Auth: magic-link, OAuth, OIDC, guest sessions",
	"Deployment: pylon dev locally, Stack0 Cloud in production",
];

export function SkillView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead
				crumbs={[{ href: "/developers", label: "Developers" }, { label: "Skill" }]}
				title="Teach Claude to write Pylon"
				lede="One file teaches Claude Code the Pylon schema, row-level policies, server functions, React client, and deploy workflow. With the skill, Claude writes Pylon that compiles. The skill ships with the framework, so it stays current."
			/>

			<Section
				id="install"
				title="Install"
				caption="Run one command. Then restart Claude Code. It loads the skill automatically."
			>
				<InstallBar methods={[{ id: "skill", label: "", command: INSTALL_CMD }]} />
				<p>
					You can also copy the file by hand into <code>~/.claude/skills/pylon/SKILL.md</code>{" "}
					(for your user) or <code>.claude/skills/pylon/SKILL.md</code> (in your repo).
				</p>
				<p className="foot">
					<span>
						served at <code>pylonsync.com/pylon-skill.md</code>
					</span>
					<a href="/pylon-skill.md">view the raw skill</a>
				</p>
			</Section>

			<Section id="teaches" title="What it teaches">
				<ul className="ruled two">
					{TEACHES.map((item, i) => (
						<li key={item}>
							<span className="n">0{i + 1}</span>
							{item}
						</li>
					))}
				</ul>
			</Section>

			<Section id="next" title="Then build" caption="Create an app and give it to Claude.">
				<InstallBar
					methods={[{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" }]}
				/>
				<p className="foot">
					<span>start from a working app.</span>
					<Link href="/developers/examples">see the example apps</Link>
				</p>
			</Section>
		</MarketingShell>
	);
}
