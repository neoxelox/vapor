### Fixed

- When macOS keeps Vapor out of a folder that you sync, such as Documents after an update, Home and the menu say so and a button opens the right page of System Settings. Before, they said only "Something went wrong". `vapor status --json` names the folder and the cause in `refusedFolder`.
