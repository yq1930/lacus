# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p77["Attachments"]
    p76["goal"]
    p75["Questions"]
    p74["PromptSuggestion"]
    p73["PrepareModelHost"]
    p72["ContextCompaction"]
    p71["CommandRules"]
    p70["PromptSources"]
    p69["ShellInput"]
    p68["Recall"]
    p67["Wait"]
    p66["WorkspaceTools"]
    p65["BranchTool"]
    p64["ToolExecution"]
    p63["Permission"]
    p62["ModelProvider"]
    p61["Loop"]
    p60["Prompt"]
    p59["ContextPreparation"]
    p58["ToolRegistry"]
    p57["InputQueue"]
    p56["SessionMethods"]
    p55["TimelineTree"]
    p54["SessionBroadcast"]
    p53["session-title"]
    p52["PartRegistry"]
    p51["Transport"]
    p50["Rpc"]
    p49["Connection"]
    p48["UiHost"]
    p47["Collaboration"]
    p46["Agents"]
    p45["CollaborationDirectory"]
    p44["AgentDirectory"]
    p43["PluginManager"]
    p42["memory"]
    p41["Environments"]
    p40["CollaborationModelPolicy"]
    p39["HooksSettings"]
    p38["PermissionRules"]
    p37["SkillsCatalog"]
    p36["ExecutionBackend"]
    p35["Scratch"]
    p34["GitWorkspace"]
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
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p77
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p16 -->|"lacus_app_server::settings::SettingsService"| p76
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p56
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p55
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p54
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p53
  p16 -->|"lacus_app_server::settings::SettingsService"| p53
  p49 -->|"lacus_app_server::connection::ConnectionHub"| p51
  p3 -->|"lacus_app_server::control::ServerControl"| p51
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p51
  p46 -->|"lacus_app_server::agents::AgentIndex"| p50
  p47 -->|"lacus_app_server::collaboration::Collaboration"| p50
  p49 -->|"lacus_app_server::connection::ConnectionHub"| p50
  p3 -->|"lacus_app_server::control::ServerControl"| p50
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p50
  p2 -->|"rutis_loader::loader::Loader"| p50
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p49
  p3 -->|"lacus_app_server::control::ServerControl"| p49
  p48 -->|"lacus_app_server::ui_host::UiHost"| p49
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p47
  p46 -->|"lacus_app_server::agents::AgentIndex"| p47
  p45 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p47
  p16 -->|"lacus_app_server::settings::SettingsService"| p47
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p46
  p44 -->|"lacus_app_server::agents::AgentDirectory"| p46
  p16 -->|"lacus_app_server::settings::SettingsService"| p46
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p46
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p46
  p2 -->|"rutis_loader::loader::Loader"| p46
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p43
  p2 -->|"rutis_loader::loader::Loader"| p43
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p16 -->|"lacus_app_server::settings::SettingsService"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p16 -->|"lacus_app_server::settings::SettingsService"| p38
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p37
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p16 -->|"lacus_app_server::settings::SettingsService"| p37
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p34
  p16 -->|"lacus_app_server::settings::SettingsService"| p34
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p33
  p16 -->|"lacus_app_server::settings::SettingsService"| p33
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p44 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p52 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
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
  p46 -->|"lacus_app_server::agents::AgentIndex"| p14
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
