# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p80["Attachments"]
    p79["goal"]
    p78["Questions"]
    p77["PromptSuggestion"]
    p76["PrepareModelHost"]
    p75["ContextCompaction"]
    p74["CommandRules"]
    p73["PromptSources"]
    p72["ShellInput"]
    p71["Recall"]
    p70["Wait"]
    p69["WorkspaceTools"]
    p68["BranchTool"]
    p67["ToolExecution"]
    p66["Permission"]
    p65["ModelProvider"]
    p64["Loop"]
    p63["Prompt"]
    p62["ContextPreparation"]
    p61["ToolRegistry"]
    p60["InputQueue"]
    p59["SessionMethods"]
    p58["TimelineTree"]
    p57["SessionBroadcast"]
    p56["session-title"]
    p55["PartRegistry"]
    p54["Transport"]
    p53["Rpc"]
    p52["ShowPane"]
    p51["Connection"]
    p50["UiHost"]
    p49["SessionHistory"]
    p48["Collaboration"]
    p47["Agents"]
    p46["CollaborationDirectory"]
    p45["AgentDirectory"]
    p44["PluginManager"]
    p43["memory"]
    p42["Environments"]
    p41["CollaborationModelPolicy"]
    p40["HooksSettings"]
    p39["PermissionRules"]
    p38["SkillsCatalog"]
    p37["ExecutionBackend"]
    p36["Scratch"]
    p35["GitWorkspace"]
    p34["output-style"]
    p33["reply-language"]
    p32["widgets"]
    p31["Terminals"]
    p30["ExecShellSettings"]
    p29["HostPlatform"]
    p28["PromptSuggestionSettings"]
    p27["ExecutionSettings"]
    p26["lsp"]
    p25["Mcp"]
    p24["McpPublication"]
    p23["AuxiliaryModelSettings"]
    p22["ModelLog"]
    p21["notifications"]
    p20["computer"]
    p19["browser"]
    p18["web"]
    p17["SettingsMethods"]
    p16["Settings"]
    p15["Modality"]
    p14["Provider"]
    p13["GrokOAuth"]
    p12["OpenAICodexOAuth"]
    p11["ManagedProviderMethods"]
    p10["PluginFiles"]
    p9["ManagedProviders"]
    p8["ManagementMethods"]
    p7["SessionStore"]
    p6["SqliteStorage"]
    p5["Aimux"]
    p4["FileStorage"]
    p3["ServerControl"]
  end
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p80
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p79
  p16 -->|"lacus_app_server::settings::SettingsService"| p79
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p78
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p77
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p56
  p16 -->|"lacus_app_server::settings::SettingsService"| p56
  p51 -->|"lacus_app_server::connection::ConnectionHub"| p54
  p3 -->|"lacus_app_server::control::ServerControl"| p54
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p54
  p47 -->|"lacus_app_server::agents::AgentIndex"| p53
  p48 -->|"lacus_app_server::collaboration::Collaboration"| p53
  p51 -->|"lacus_app_server::connection::ConnectionHub"| p53
  p3 -->|"lacus_app_server::control::ServerControl"| p53
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p53
  p2 -->|"rutis_loader::loader::Loader"| p53
  p51 -->|"lacus_agent_capabilities::environment_clients::SessionClientsHost"| p52
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p52
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p52
  p31 -->|"lacus_app_server::terminals::TerminalNames"| p52
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p51
  p3 -->|"lacus_app_server::control::ServerControl"| p51
  p50 -->|"lacus_app_server::ui_host::UiHost"| p51
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p49
  p47 -->|"lacus_app_server::agents::AgentIndex"| p49
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p48
  p47 -->|"lacus_app_server::agents::AgentIndex"| p48
  p46 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p48
  p16 -->|"lacus_app_server::settings::SettingsService"| p48
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p47
  p45 -->|"lacus_app_server::agents::AgentDirectory"| p47
  p16 -->|"lacus_app_server::settings::SettingsService"| p47
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p47
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p47
  p2 -->|"rutis_loader::loader::Loader"| p47
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p44
  p2 -->|"rutis_loader::loader::Loader"| p44
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p43
  p16 -->|"lacus_app_server::settings::SettingsService"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p16 -->|"lacus_app_server::settings::SettingsService"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p38
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p16 -->|"lacus_app_server::settings::SettingsService"| p38
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p16 -->|"lacus_app_server::settings::SettingsService"| p35
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p34
  p16 -->|"lacus_app_server::settings::SettingsService"| p34
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p33
  p16 -->|"lacus_app_server::settings::SettingsService"| p33
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p45 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p19
  p55 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
  p16 -->|"lacus_app_server::settings::SettingsService"| p18
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p17
  p16 -->|"lacus_app_server::settings::SettingsService"| p17
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p16
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p16
  p14 -->|"lacus_agent_capabilities::host::ModelSelectionHost"| p15
  p14 -->|"lacus_agent_capabilities::host::SelectableModelsHost"| p15
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p15
  p16 -->|"lacus_app_server::settings::SettingsService"| p15
  p5 -->|"lacus_agent_capabilities::host::ModelHost"| p14
  p47 -->|"lacus_app_server::agents::AgentIndex"| p14
  p12 -->|"lacus_app_server::codex_oauth::OpenAICodexOAuthService"| p14
  p13 -->|"lacus_app_server::grok_oauth::GrokOAuthService"| p14
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p14
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p14
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p14
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p13
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p13
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p12
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p12
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p11
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p11
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p10
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p7
```
