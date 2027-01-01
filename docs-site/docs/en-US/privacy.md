# Privacy Policy

**Last updated: January 1, 2027**

Canonical URL: [https://docs.navop.dev/en-US/privacy](https://docs.navop.dev/en-US/privacy)

[简体中文](/privacy) · [繁體中文](/zh-TW/privacy)

This policy applies to the **Navop**, **Navop Shell**, and **Navop Data** desktop applications, and to the optional Navop account, team, synchronization, update, and download services. It also describes the local data handled by `navop-server`; a person or organization deploying that server is responsible for its own hosting, access logs, and privacy notices.

Navop is maintained independently by its project maintainer ("Navop", "we", or "us"). Contact: [xiaofei.hf@gmail.com](mailto:xiaofei.hf@gmail.com).

Navop is local-first. An account is not required for local-only use. Information remains on your device unless you use a feature that connects to a remote service, enable synchronization, submit content to an AI provider or external Agent, or share it yourself.

## 1. Information Navop handles

The information handled depends on the features you enable and the content you enter or access.

| Category | Examples | Primary storage or destination |
| --- | --- | --- |
| Connection configuration | Connection names, groups, notes, hostnames or IP addresses, ports, usernames, database names, file paths, proxy and jump-host settings | Local application data; your selected sync backend if enabled |
| Connection credentials | Database and server passwords, SSH private keys and passphrases, keychain entries, OTP-related settings, WebDAV credentials, and other saved authentication material | Encrypted local storage as described below; the target service during authentication; encrypted sync records if selected |
| Work content and history | SQL and saved queries, query results, terminal commands and output, session recordings, quick commands, import/export files, Notes, and resource metadata | Local application data or a location you choose; selected sync content if enabled |
| AI and Agent data | Provider names, API keys, base URLs, custom headers, model settings, prompts, attachments, referenced schemas or query rows, file excerpts, terminal output, tool calls, and model responses | Local provider configuration and conversation history; the configured AI provider, proxy, or external Agent when used |
| Account and team information | Email address, password or one-time code submitted for authentication, account and team identifiers, roles, membership, invitations, and workspace metadata | Navop account/team service when those features are used |
| Sync information | Sync scope, backend settings, record types and identifiers, timestamps, versions, checksums, deletion markers, conflict data, and encrypted records | Local data and your selected Folder, Git, WebDAV, personal, or team sync backend |
| Diagnostics and local logs | Application version, operating-system context, file paths, hosts, connection state, error messages, and operational events | Local log files; information you choose to include in a support request |
| Update and download requests | Requested URL, application/edition and update-channel context where supplied, IP address, timestamp, and standard HTTP or network logs | The configured update manifest, download mirror, extension marketplace, or package host |

Navop does not receive the contents of operations that remain entirely local. Remote databases, servers, and other target systems process the queries, commands, files, and credentials you send to them under their own policies.

## 2. Local storage and credential security

Navop stores application data in the per-user configuration, data, and cache directories of your operating system. Portable mode instead uses the `data` directory beside the executable, or a directory you explicitly select. See [Install and update](./guide/install-update#data-directory-and-keychain) for platform-specific locations.

Saved connection secrets such as database passwords and SSH private keys are encrypted locally with your master key. If you choose to remember the master key, Navop can use the operating system's credential store where supported. A protected local-file option is also available; portable mode does not remember the master key by default. Losing the master key can make encrypted data unrecoverable, and the website cannot recover it for you.

**Not every locally stored item is encrypted with the master key.** AI provider configuration (including saved API keys and custom headers), conversations, SQL or terminal history, logs, ordinary Notes, and exported files can be stored as readable local application data. Protect your OS account, data directory, portable media, backups, and exported files accordingly. Use operating-system disk encryption and restrictive file permissions where appropriate.

Transport protection depends on the protocol and endpoint you configure. Prefer SSH, HTTPS, TLS, and certificate verification. Protocols or endpoints without encryption, such as Telnet, plain FTP, or HTTP, can expose transmitted data and credentials to the network.

## 3. How information is used

Information is used to:

- save and open the connections, workspaces, Notes, conversations, and settings you request;
- authenticate to the databases, servers, AI providers, and other endpoints you select;
- provide account, team membership, encrypted synchronization, conflict handling, and key rotation;
- record history, session logs, and diagnostics for the features you use;
- check for and deliver application or extension updates; and
- maintain security, troubleshoot failures, and respond to support or privacy requests.

We do not sell personal information. We do not use your saved connection contents, prompts, or work data for advertising.

## 4. AI providers and external Agents

When you configure or use an AI provider, Navop sends requests to the provider, enterprise proxy, or custom base URL you select. Testing or loading models can transmit authentication material. Sending a prompt can also transmit conversation context, instructions, attachments, referenced resource content, tool definitions, tool output, and model parameters needed for the request.

External ACP Agents and other AI clients can process data through their own processes, model providers, logs, and retention systems. Navop's local deletion of a conversation does not delete copies already received by a provider or Agent.

Review the destination and its privacy policy before submitting sensitive schemas, query rows, files, screenshots, terminal output, or credentials. Provide only the minimum necessary context. AI provider and Agent retention is governed by the applicable third-party terms, not by this policy.

## 5. Personal and team synchronization

Personal sync can use a Folder, Git repository, WebDAV server, or another backend offered by the application. A Folder remains local unless the selected folder is itself managed by a third-party file-sync service. Git and WebDAV can transmit records to the remote service you configure.

Depending on your selected sync scope, records can include connections, workspaces, credential-vault entries, Notes, saved SQL, quick commands, SFTP favorites, settings, and LLM provider configuration. Sync payloads are encrypted locally before upload. The sync service can still process account, team, record, and network metadata such as identifiers, record types, timestamps, versions, checksums, deletion markers, IP addresses, and operational logs.

Team-shared records are encrypted with a team key. Authorized team members or administrators who possess the applicable key may be able to decrypt shared content. Removing a member from a team does not revoke credentials in the underlying database, SSH, cloud, or other target system.

## 6. Service providers, processors, and third parties

Data is transmitted only to the services required by the features you use or the destinations you configure:

| Recipient or processor | Role and data involved |
| --- | --- |
| Navop account/team service and its hosting/network providers | Authentication, account and membership management, team metadata, encrypted sync records, and service security logs |
| Your Folder, Git, WebDAV, or self-hosted sync provider | Storage and transfer of sync configuration, metadata, encrypted records, and any credentials required to access that backend |
| Your AI provider, custom API endpoint, enterprise proxy, or external Agent | Authentication, prompts and context, attachments, tool data, and responses needed to provide the requested AI function |
| Your databases, SSH/SFTP/FTP servers, remote desktops, and other target systems | Authentication and the queries, commands, files, or remote-session data you choose to send |
| Update, download, and package providers | Update manifests, installers, extensions, and related network logs. These can include the Cloudflare R2 mirror at `navop.pdyyds.cn`, GitHub, CNB, npm, or another mirror you select |
| Extension and remote-desktop providers | The capabilities and network access you grant through the installed extension or provider |

These third parties can act as independent controllers or as processors under their own terms. Their retention, security, subprocessors, and international transfers are governed by their own policies. A self-hosted Navop deployment is controlled by its operator rather than by the Navop project maintainer.

We may disclose information if required by applicable law, to protect the security or rights of Navop or its users, or as part of a project or service transfer. We do not disclose locally stored content to a third party except through a feature or destination described above or one you choose.

## 7. Retention and deletion

- **Local data:** retained until you delete the relevant item, clear its history, remove the data directory, or the application rotates or replaces the applicable cache or log. Uninstalling Navop normally does **not** delete connections, settings, history, logs, or remembered credential-store entries. Follow the [uninstall and data-removal guide](./guide/install-update#uninstall-and-keep-data) for full cleanup.
- **Portable data:** remains in the selected portable `data` directory until you delete it. Backups and copies are separate and must also be removed.
- **Sync data:** deleting a record can propagate during a later synchronization. Deletion markers, conflicts, version history, server backups, or third-party version control can persist according to the backend's behavior. Signing out alone does not necessarily erase local or remote copies.
- **Account and team data:** retained while needed to provide the service, maintain security, resolve disputes, or meet legal obligations. To request deletion of Navop-hosted account data, contact us using the address below. Team-controlled content can require action by a team Owner or Admin.
- **AI, remote-system, extension, and download data:** retained by the relevant third party under its own policy. Deleting local data does not erase third-party copies.

To request deletion or another privacy action, email [xiaofei.hf@gmail.com](mailto:xiaofei.hf@gmail.com). We can ask for information reasonably needed to verify the request. Some records can be retained where required by law or for security and fraud prevention.

## 8. Your choices, consent, and rights

You can:

- use local features without creating a Navop account;
- avoid saving credentials or request credentials at connection time where supported;
- choose whether to configure an AI provider, external Agent, team, or sync backend, and limit the selected sync scope;
- disable automatic update checks in supported installed builds, or use a portable build that does not check automatically;
- review, correct, export, or delete local content through the application or its data files;
- avoid sharing logs, or redact them before submitting a support request; and
- contact us about access, correction, deletion, restriction, objection, portability, or other rights available under applicable law.

By enabling an optional network feature and submitting information to it, you instruct Navop to process that information as described in this policy. Where applicable law requires consent, your action constitutes that consent. You can withdraw consent for future processing by disabling the feature, stopping synchronization, deleting local content, signing out, or requesting account deletion. Withdrawal does not affect processing already performed or copies held under third-party retention policies.

## 9. International processing

Your configured AI providers, sync backends, target systems, download mirrors, and Navop service providers can operate in other countries or regions. Information can therefore be processed outside your place of residence, where different data-protection rules can apply. You are responsible for selecting endpoints and third-party services appropriate for your data and organization.

## 10. Children's privacy

Navop is a developer and operations tool and is not directed to children. Do not use the account or team service to submit a child's personal information unless you are legally authorized to do so. Contact us if you believe such information was submitted improperly.

## 11. Changes to this policy

We can update this policy as features or legal requirements change. The latest version and its update date will remain at the canonical URL above. Material changes can also be announced through the project repository, documentation, or release notes. Continued use after an updated policy takes effect is subject to the updated policy, except where applicable law requires another form of notice or consent.

## 12. Contact

For privacy questions, requests, or concerns, contact:

**Navop project maintainer**

- Email: [xiaofei.hf@gmail.com](mailto:xiaofei.hf@gmail.com)
- Project: [https://github.com/feigeCode/navop](https://github.com/feigeCode/navop)
